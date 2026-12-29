/**
 * Behavioral & wire-contract suite for Web PWA Direct-Store caller hookup (Option B):
 * - `/config.json` auto-discovery (`stores[]`, `default_store` / `activeStoreId`)
 * - Pure 6-primitive client-side Swarm views (`channels`, `feed`, `thread`, `tasks`, `agents`) via
 *   `POST /api/v1/query`, `POST /api/v1/read`, and `POST /api/v1/table_revs` with `304` ETag cache
 * - Direct `/api/v1/commit` (`client_op_id`, `PutNode`, `PutEdge`) & `/api/v1/events` (`Last-Event-ID`)
 * - Zero `/api/v1/projections/*` and zero legacy `/api/*` calls
 * - Multi-store isolation across 2 stores (`switchStore`)
 * - Fail-closed `401`/`403` auth UI without tight retry loops or token leaks
 * - Seamless legacy fallback on `/config.json` `404` / `204` / empty `stores[]` / `200 text/html`
 */

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { registerHooks } from 'node:module';
import type { AddressInfo } from 'node:net';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && specifier.endsWith('.js') && context.parentURL) {
      const parentDir = dirname(fileURLToPath(context.parentURL));
      const rawPath = resolve(parentDir, specifier);
      if (!existsSync(rawPath)) {
        const tsPath = resolve(parentDir, `${specifier.slice(0, -3)}.ts`);
        if (existsSync(tsPath)) return { url: pathToFileURL(tsPath).href, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

const { bootAutoStoreShell, mountDirectStoreShell } = await import('../shell/direct_store_boot.ts');
const { StoreConnectionPool, loadStoreConfigJson } = await import('../shell/store_http_client.ts');
const { tryBootStaticDirectStore } = await import('../shell/shell_boot.ts');

const FORBIDDEN_SUBSTRINGS = [
  '/api/v1/projections/',
];
const FORBIDDEN_LEGACY_PREFIXES = [
  '/api/channels',
  '/api/feed',
  '/api/thread',
  '/api/tasks',
  '/api/agents',
  '/api/reply',
  '/api/mvp/plugins',
];
const hasForbiddenPath = (pathname: string): boolean =>
  FORBIDDEN_SUBSTRINGS.some((s) => pathname.includes(s)) ||
  FORBIDDEN_LEGACY_PREFIXES.some((p) => pathname.startsWith(p));

const servers: Server[] = [];
afterEach(async () => {
  await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => {
    s.closeAllConnections?.();
    s.close(() => r());
  })));
});

interface ReqLog {
  readonly method: string;
  readonly url: string;
  readonly pathname: string;
  readonly auth: string | undefined;
  readonly inm: string | undefined;
  readonly lastEventId: string | undefined;
  readonly body: string;
}

async function startServer(
  handler: (req: IncomingMessage, res: ServerResponse, body: string, log: ReqLog) => void | Promise<void>,
): Promise<{ server: Server; url: string; logs: ReqLog[] }> {
  const logs: ReqLog[] = [];
  const server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      const body = Buffer.concat(chunks).toString('utf8');
      const rawUrl = req.url ?? '/';
      const parsed = new URL(rawUrl, 'http://127.0.0.1');
      const entry: ReqLog = {
        method: req.method ?? 'GET',
        url: rawUrl,
        pathname: parsed.pathname,
        auth: req.headers.authorization,
        inm: req.headers['if-none-match'] as string | undefined,
        lastEventId: req.headers['last-event-id'] as string | undefined,
        body,
      };
      logs.push(entry);
      void Promise.resolve(handler(req, res, body, entry)).catch((e) => {
        if (!res.headersSent) res.writeHead(500);
        res.end(String(e));
      });
    });
  });
  await new Promise<void>((resolveListen) => server.listen(0, '127.0.0.1', resolveListen));
  servers.push(server);
  const { port } = server.address() as AddressInfo;
  return { server, url: `http://127.0.0.1:${port}`, logs };
}

function sendJson(res: ServerResponse, status: number, body: unknown, hdrs: Record<string, string> = {}) {
  res.writeHead(status, { 'content-type': 'application/json', ...hdrs });
  res.end(JSON.stringify(body));
}

async function waitFor(pred: () => boolean, label: string, ms = 2500): Promise<void> {
  const end = Date.now() + ms;
  while (!pred()) {
    if (Date.now() > end) throw new Error(`Timed out waiting for: ${label}`);
    await new Promise((r) => setTimeout(r, 10));
  }
}

function makeFakeDom() {
  class FakeElement {
    tagName: string;
    dataset: Record<string, string> = {};
    style: Record<string, string> = {};
    children: FakeElement[] = [];
    attrs = new Map<string, string>();
    listeners = new Map<string, Array<(ev: unknown) => void>>();
    textContent = '';
    value = '';
    type = '';
    placeholder = '';
    autocomplete = '';
    hidden = false;
    ownerDocument: FakeDocument;

    constructor(tag: string, doc: FakeDocument) {
      this.tagName = tag.toUpperCase();
      this.ownerDocument = doc;
    }

    setAttribute(k: string, v: string) { this.attrs.set(k, v); }
    getAttribute(k: string) { return this.attrs.get(k) ?? null; }
    appendChild(c: FakeElement) { this.children.push(c); return c; }
    append(...cs: FakeElement[]) { this.children.push(...cs); }
    replaceChildren(...cs: FakeElement[]) { this.children = [...cs]; }
    addEventListener(type: string, fn: (ev: unknown) => void) {
      const list = this.listeners.get(type) ?? [];
      list.push(fn);
      this.listeners.set(type, list);
    }
    dispatchEvent(type: string, extra: Record<string, unknown> = {}) {
      const ev = { type, preventDefault() {}, ...extra };
      for (const fn of this.listeners.get(type) ?? []) fn(ev);
    }
    findAll(pred: (el: FakeElement) => boolean): FakeElement[] {
      const out: FakeElement[] = [];
      const walk = (el: FakeElement) => {
        if (pred(el)) out.push(el);
        for (const c of el.children) walk(c);
      };
      walk(this);
      return out;
    }
    findOne(pred: (el: FakeElement) => boolean): FakeElement | null {
      return this.findAll(pred)[0] ?? null;
    }
  }

  class FakeDocument {
    root: FakeElement;
    constructor() {
      this.root = new FakeElement('div', this);
    }
    createElement(tag: string): FakeElement {
      return new FakeElement(tag, this);
    }
    getElementById(id: string): FakeElement | null {
      return id === 'imp-root' ? this.root : null;
    }
  }

  const doc = new FakeDocument();
  return { doc, root: doc.root };
}

function handlePrimitiveStoreRequest(
  opts: {
    readonly storeId: string;
    readonly storeUid: string;
    readonly channelName?: string;
    readonly postText?: string;
    readonly taskTitle?: string;
    readonly agentId?: string;
    readonly commits?: Array<{ client_op_id: string; ops: unknown[] }>;
    readonly onSse?: (res: ServerResponse) => void;
    readonly queryDelayMs?: number;
    readonly bumpPostText?: { set: (txt: string) => void };
  },
) {
  const ch = opts.channelName ?? 'eng';
  const postText = opts.postText ?? 'Hello Swarm';
  const taskTitle = opts.taskTitle ?? 'Wire S3c-ui';
  const agentId = opts.agentId ?? 'worker-1';
  let dynamicPostText = postText;
  let etagRev = 1;
  if (opts.bumpPostText) {
    opts.bumpPostText.set = (txt: string) => {
      dynamicPostText = txt;
      etagRev += 1;
    };
  }
  const msgNode = () => ({
    id: 'post-1',
    tags: ['message'],
    owner: 'human:alice',
    body: { body: dynamicPostText, channel: 'main' },
    version: etagRev,
    created_at: 100,
    updated_at: 100 + etagRev,
  });
  const replyNode = {
    id: 'post-2',
    tags: ['message'],
    owner: 'agent:worker-1',
    body: { body: 'Reply 1', thread_id: 'post-1', channel: 'main' },
    version: 1,
    created_at: 110,
    updated_at: 110,
  };

  return async (_req: IncomingMessage, res: ServerResponse, body: string, log: ReqLog, sub: string): Promise<boolean> => {
    const syncHdrs = {
      'x-imp-store-seq': '42',
      'x-imp-store-uid': opts.storeUid,
      'x-imp-store-schema-version': '1',
      'x-imp-store-floor-seq': '0',
    };
    if (sub === '/table_revs' && log.method === 'POST') {
      const etag = `W/"revs:${opts.storeUid}:${etagRev}"`;
      if (log.inm === etag) { res.writeHead(304, { etag, ...syncHdrs }); res.end(); return true; }
      sendJson(res, 200, { revs: { channel_acls: 1, store_members: 1 } }, { etag, ...syncHdrs });
      return true;
    }
    if (sub === '/read' && log.method === 'POST') {
      const parsed = JSON.parse(body) as { read?: { Node?: { id: string }; Edges?: { src?: string } } };
      if (parsed.read?.Node) {
        const nid = parsed.read.Node.id;
        const etag = `W/"node:${opts.storeUid}:${nid}:${etagRev}"`;
        if (log.inm === etag) { res.writeHead(304, { etag, ...syncHdrs }); res.end(); return true; }
        const node = nid === 'post-1' ? msgNode() : nid === 'post-2' ? replyNode : null;
        sendJson(res, 200, { result: { Node: node } }, { etag, ...syncHdrs });
        return true;
      }
      if (parsed.read?.Edges) {
        const src = parsed.read.Edges.src;
        const etag = `W/"edges:${opts.storeUid}:${src ?? ''}:${etagRev}"`;
        if (log.inm === etag) { res.writeHead(304, { etag, ...syncHdrs }); res.end(); return true; }
        const edges = src === 'post-2'
          ? [{ src: 'post-2', dst: 'node:post-1', kind: 'replies_to', created_at: 110 }]
          : [];
        sendJson(res, 200, { result: { Edges: edges } }, { etag, ...syncHdrs });
        return true;
      }
    }
    if (sub === '/query' && log.method === 'POST') {
      if (opts.queryDelayMs) await new Promise((r) => setTimeout(r, opts.queryDelayMs));
      const parsed = JSON.parse(body) as { op: string; query: { tag?: string; root_id?: string } };
      if (parsed.op === 'tagged_page') {
        const tag = parsed.query.tag ?? '';
        const etag = `W/"q:${opts.storeUid}:${tag}:${etagRev}"`;
        if (log.inm === etag) { res.writeHead(304, { etag, ...syncHdrs }); res.end(); return true; }
        let items: unknown[] = [];
        if (tag === 'user_channel') {
          items = [{ created_at: 50, node: { id: `channel:${ch}`, tags: ['user_channel'], owner: 'human:alice', body: { id: ch, label: ch }, version: 1, updated_at: 50 }, out_edges: [] }];
        } else if (tag === 'plugin_channel') {
          items = [
            { created_at: 40, node: { id: 'channel:disabled-plugin', tags: ['plugin_channel'], owner: 'system', body: { id: 'disabled-plugin', label: 'disabled-plugin', enabled: false, visible: true, order: 10 }, version: 1, updated_at: 40 }, out_edges: [] },
          ];
        } else if (tag === 'message') {
          items = [{ created_at: 100, node: msgNode(), out_edges: [], incoming_summary: { count: 1, last_created_at: 110, last_id: 'post-2', owners: ['agent:worker-1'] } }];
        } else if (tag === 'post') {
          items = [];
        } else if (tag === 'task') {
          items = [{
            created_at: 100,
            node: {
              id: 'task-1',
              tags: ['task', 'status:in_progress', 'priority:0', 'ui'],
              owner: 'human:alice',
              body: { title: taskTitle, description: 'Option B', owner: 'worker-1', channel: 'impromptu', reviewers: ['reviewer-1'], required_approvals: 1 },
              version: 1,
              updated_at: 100,
            },
            out_edges: [{ src: 'task-1', dst: 'agent:worker-1', kind: 'assigned_to', created_at: 100 }],
          }];
        } else if (tag === 'actor') {
          items = [{
            created_at: 90,
            node: {
              id: `agent:${agentId}`,
              tags: ['actor', 'agent', 'role:worker', 'status:working'],
              owner: 'system',
              body: { display_name: agentId },
              version: 1,
              updated_at: 90,
            },
            out_edges: [{ src: `agent:${agentId}`, dst: 'node:task-1', kind: 'working_on', created_at: 95 }],
          }];
        }
        sendJson(res, 200, { result: { items, exhausted: true } }, { etag, ...syncHdrs });
        return true;
      }
      if (parsed.op === 'incoming_tree') {
        const rid = parsed.query.root_id ?? '';
        const etag = `W/"tree:${opts.storeUid}:${rid}:${etagRev}"`;
        if (log.inm === etag) { res.writeHead(304, { etag, ...syncHdrs }); res.end(); return true; }
        sendJson(res, 200, {
          result: {
            items: [{ edge: { src: 'post-2', dst: 'node:post-1', kind: 'replies_to', created_at: 110 }, node: replyNode }],
            has_more: false,
          },
        }, { etag, ...syncHdrs });
        return true;
      }
    }
    if (sub === '/commit' && log.method === 'POST') {
      const parsed = JSON.parse(body) as { client_op_id: string; ops: unknown[] };
      opts.commits?.push(parsed);
      dynamicPostText = 'Updated via SSE commit';
      etagRev += 1;
      sendJson(res, 200, {
        head_seq: 42,
        nodes: [{ id: `msg-${parsed.client_op_id}`, tags: ['message'], owner: 'human:alice', body: { body: 'Direct reply!' }, version: 1, updated_at: 200 }],
        edges: [],
        table_rows: [],
        deleted_rows: [],
        events: [],
      });
      return true;
    }
    if (sub === '/events') {
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      res.write(`event: hello\ndata: {"store_uid":"${opts.storeUid}","schema_version":1,"head_seq":42,"events_floor_seq":0}\n\n`);
      res.write('id: 43\nevent: store_event\ndata: {"seq":43,"kind":"custom.ping","actor":"human:alice","target":"post-1","payload":{},"created_at":201}\n\n');
      opts.onSse?.(res);
      return true;
    }
    return false;
  };
}

describe('Direct-Store Web PWA shell caller hookup (S3c-ui Option B)', () => {
  it('computes all 5 Swarm views via 6 primitives with 304 ETag, commits canonical body.body, streams SSE, and makes ZERO projection or legacy calls', async () => {
    let requireAuth = false;
    let sseRes: ServerResponse | null = null;
    const commits: Array<{ client_op_id: string; ops: unknown[] }> = [];
    const storeHandler = handlePrimitiveStoreRequest({
      storeId: 'alpha',
      storeUid: 'uid-alpha',
      commits,
      onSse: (res) => { sseRes = res; },
    });

    const hostSrv = await startServer(async (req, res, body, log) => {
      if (log.pathname === '/config.json') {
        return sendJson(res, 200, {
          service: 'impromptu',
          role: 'ui',
          default_store: 'alpha',
          stores: [{ id: 'alpha', url: '/stores/alpha', label: 'Alpha Store' }],
        });
      }
      if (log.pathname.startsWith('/stores/alpha/api/v1/')) {
        if (requireAuth && log.auth !== 'Bearer tok-alpha-2') {
          return sendJson(res, 401, { ok: false, code: 'E_UNAUTHORIZED', error: 'missing bearer' });
        }
        const sub = log.pathname.slice('/stores/alpha/api/v1'.length);
        if (await storeHandler(req, res, body, log, sub)) return;
      }
      sendJson(res, 404, { error: 'unexpected route' });
    });

    const hostFetch: typeof fetch = (input, init) => {
      const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const target = urlStr.startsWith('/') ? `${hostSrv.url}${urlStr}` : urlStr;
      return fetch(target, init);
    };

    const boot = await bootAutoStoreShell({
      baseUrl: hostSrv.url,
      fetch: hostFetch,
      authForStore: () => ({ kind: 'bearer', token: 'tok-alpha-1' }),
    });
    assert.equal(boot.mode, 'direct');
    if (boot.mode !== 'direct') return;

    try {
      assert.equal(boot.getState().activeStoreId, 'alpha');

      const ch1 = await boot.fetchChannels({ limit: 50 });
      const [fd1, th1, tk1, ag1] = await Promise.all([
        boot.fetchFeed({ channel: 'main' }),
        boot.fetchThread('post-2'),
        boot.fetchTasks({ status: 'in_progress' }),
        boot.fetchAgents({ role: 'worker' }),
      ]);
      assert.equal(ch1.fromCache, false);
      assert.deepEqual(ch1.data.channels, ['main', 'eng']);
      assert.equal(fd1.data.posts[0]?.id, 'post-1');
      assert.equal(th1.data.thread_root_id, 'post-1');
      assert.equal(th1.data.replies.length, 1);
      assert.equal(tk1.data.tasks[0]?.id, 'task-1');
      assert.deepEqual(tk1.data.tasks[0]?.assigned_to, ['worker-1']);
      assert.equal(ag1.data.agents[0]?.id, 'worker-1');
      assert.equal(ag1.data.agents[0]?.working_on, 'task-1');

      // sourceView uses canonical view:<name> tag (P2-1) and disabled plugin channels stay excluded.
      await boot.fetchFeed({ channel: 'main', sourceView: 'inbox' });
      const inboxQuery = hostSrv.logs.find(
        (l) => l.pathname.endsWith('/api/v1/query') && l.body.includes('"view:inbox"'),
      );
      assert.ok(inboxQuery, 'sourceView must query canonical view:inbox tag');
      assert.equal(ch1.data.channels.includes('disabled-plugin'), false);

      const [ch2, fd2, th2, tk2, ag2] = await Promise.all([
        boot.fetchChannels({ limit: 50 }),
        boot.fetchFeed({ channel: 'main' }),
        boot.fetchThread('post-2'),
        boot.fetchTasks({ status: 'in_progress' }),
        boot.fetchAgents({ role: 'worker' }),
      ]);
      assert.equal(ch2.fromCache, true);
      assert.equal(fd2.fromCache, true);
      assert.equal(th2.fromCache, true);
      assert.equal(tk2.fromCache, true);
      assert.equal(ag2.fromCache, true);
      assert.ok(hostSrv.logs.some((l) => l.pathname.endsWith('/api/v1/query') && Boolean(l.inm)));

      const cRes = await boot.commitReply({
        body: 'Direct reply!',
        channel: 'eng',
        threadRootId: 'post-1',
        clientOpId: 'op-direct-test-1',
      });
      assert.equal(cRes.ok, true);
      assert.equal(commits.length, 1);
      assert.equal(commits[0]?.client_op_id, 'op-direct-test-1');
      const opsJson = JSON.stringify(commits[0]?.ops);
      assert.ok(opsJson.includes('"body":"Direct reply!"'));
      assert.ok(opsJson.includes('"replies_to"'));
      assert.ok(opsJson.includes('"channel:eng"'));

      const seenEvs: string[] = [];
      const stopSse = boot.connectStream({ onEvent: (ev) => seenEvs.push(ev.kind) });
      await waitFor(() => boot.getStoreState('alpha')?.lastEventId === '43', 'SSE id 43');
      assert.equal(boot.getStoreState('alpha')?.headSeq, 43);
      assert.ok(seenEvs.includes('hello'));
      assert.ok(seenEvs.includes('delta'));
      sseRes?.end();
      await waitFor(
        () => hostSrv.logs.some((l) => l.pathname.endsWith('/events') && l.lastEventId === '43'),
        'SSE reconnect with Last-Event-ID: 43',
      );
      stopSse();

      requireAuth = true;
      const beforeFailEvents = hostSrv.logs.filter((l) => l.pathname.endsWith('/events')).length;
      const stopFailSse = boot.connectStream();
      await waitFor(() => boot.getStoreState('alpha')?.authRequired === true, 'authRequired after SSE 401');
      await new Promise((r) => setTimeout(r, 320));
      const afterFailEvents = hostSrv.logs.filter((l) => l.pathname.endsWith('/events')).length;
      assert.equal(afterFailEvents - beforeFailEvents, 1, 'SSE must stop immediately on 401 without retry loop');
      stopFailSse();

      await assert.rejects(boot.fetchFeed({ channel: 'eng' }));
      assert.equal(boot.getStoreState('alpha')?.authRequired, true);
      assert.equal(boot.getStoreState('alpha')?.feed, null);
      assert.equal(JSON.stringify(boot.getState()).includes('tok-alpha'), false, 'token must never leak into state');

      boot.setStoreAuth('alpha', { kind: 'bearer', token: 'tok-alpha-2' });
      assert.equal(boot.getStoreState('alpha')?.authRequired, false);
      const fdAfterAuth = await boot.fetchFeed({ channel: 'main' });
      assert.equal(fdAfterAuth.fromCache, false);

      // 403 permission denied must NOT wipe projections or flip authRequired, whereas plain 403 auth does.
      const permSrv = await startServer((_req, res) => {
        sendJson(res, 403, { ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' });
      });
      const permBoot = await bootAutoStoreShell({
        config: { stores: [{ id: 'perm', url: permSrv.url }] },
        authForStore: () => ({ kind: 'bearer', token: 'tok-perm' }),
      });
      assert.equal(permBoot.mode, 'direct');
      if (permBoot.mode === 'direct') {
        try {
          await assert.rejects(() => permBoot.fetchFeed());
          assert.equal(permBoot.getStoreState('perm')?.authRequired, false);
        } finally {
          permBoot.close();
        }
      }

      const badCalls = hostSrv.logs.filter((l) => hasForbiddenPath(l.pathname));
      assert.deepEqual(badCalls, []);
    } finally {
      boot.close();
    }
  });

  it('isolates auth, ETags, Last-Event-ID, DOM clearing, and fences stale responses across 2-store switches', async () => {
    let sseA: ServerResponse | null = null;
    const hA = handlePrimitiveStoreRequest({
      storeId: 'store-a',
      storeUid: 'uid-a',
      channelName: 'alpha-only',
      postText: 'From Store A',
      queryDelayMs: 60,
      onSse: (r) => { sseA = r; },
    });
    const hB = handlePrimitiveStoreRequest({ storeId: 'store-b', storeUid: 'uid-b', channelName: 'beta-only', postText: 'From Store B' });

    const srvA = await startServer(async (req, res, body, log) => {
      if (log.auth !== 'Bearer tok-A') return sendJson(res, 401, { code: 'E_UNAUTHORIZED', error: 'bad A token' });
      if (await hA(req, res, body, log, log.pathname.replace(/^\/api\/v1/, ''))) return;
      sendJson(res, 404, { error: 'not found' });
    });
    const srvB = await startServer(async (req, res, body, log) => {
      if (log.auth !== 'Bearer tok-B') return sendJson(res, 403, { code: 'E_UNAUTHORIZED', error: 'bad B token' });
      if (await hB(req, res, body, log, log.pathname.replace(/^\/api\/v1/, ''))) return;
      sendJson(res, 404, { error: 'not found' });
    });

    const authHits: string[] = [];
    const boot = await bootAutoStoreShell({
      config: {
        activeStoreId: 'store-a',
        stores: [
          { id: 'store-a', url: srvA.url, label: 'Store A' },
          { id: 'store-b', url: srvB.url, label: 'Store B' },
        ],
      },
      authForStore: (s) => ({ kind: 'bearer', token: s.id === 'store-a' ? 'tok-A' : 'tok-B' }),
      onAuthRequired: (sid) => authHits.push(sid),
    });
    assert.equal(boot.mode, 'direct');
    if (boot.mode !== 'direct') return;

    const { doc, root } = makeFakeDom();
    const unmount = mountDirectStoreShell(root as unknown as HTMLElement, boot, { doc: doc as unknown as Document });
    try {
      // Connect SSE on store-a and verify lastEventId === '43' before switching.
      const stopA = boot.connectStream();
      await waitFor(() => boot.getStoreState('store-a')?.lastEventId === '43', 'store-a lastEventId 43');
      stopA();
      sseA?.end();

      // Slow fetch on store-a raced against switchStore('store-b'): stale A response must not pollute store-b.
      const slowA = boot.fetchFeed().catch((e: unknown) => e);
      await boot.switchStore('store-b');
      await boot.refreshActiveWorkspace();
      await slowA;

      assert.equal(boot.getState().activeStoreId, 'store-b');
      assert.equal(boot.getStoreState('store-a')?.feed, null);
      assert.ok(root.findOne((el) => el.textContent.includes('From Store B')));
      assert.equal(root.findOne((el) => el.textContent.includes('From Store A')), null);

      // Invalid switchStore throws without wiping store-b's feed.
      await assert.rejects(() => boot.switchStore('missing-store'));
      assert.equal(boot.getState().activeStoreId, 'store-b');
      assert.ok(boot.getStoreState('store-b')?.feed?.posts.length);

      // Zero cross-store token, ETag, or Last-Event-ID bleed.
      assert.ok(srvA.logs.every((l) => l.auth === 'Bearer tok-A'));
      assert.ok(srvB.logs.every((l) => l.auth === 'Bearer tok-B'));
      assert.ok(srvB.logs.every((l) => !l.inm?.includes('uid-a') && l.lastEventId !== '43'));

      // Switching via dropdown to an authRequired store must hide bodyGrid AND clear Store A/B DOM nodes.
      boot.setStoreAuth('store-b', { kind: 'bearer', token: 'wrong-tok' });
      await assert.rejects(() => boot.fetchFeed());
      const authBox = root.findOne((el) => el.dataset['impAuthRequired'] === '1');
      const bodyGrid = root.findOne((el) => el.dataset['impDirectShell'] === '1');
      const composerForm = root.findOne((el) => el.dataset['impDirectComposer'] === '1');
      const mainContent = root.findOne((el) => el.dataset['impMainContent'] === '1');
      assert.equal(authBox?.hidden, false);
      assert.equal(bodyGrid?.hidden, true);
      assert.equal(bodyGrid?.style['display'], 'none');
      assert.equal(composerForm?.hidden, true);
      assert.equal(composerForm?.style['display'], 'none');
      assert.equal(mainContent?.findOne((el) => el.tagName === 'ARTICLE'), null);
      assert.equal(authHits.filter((x) => x === 'store-b').length, 1);
      assert.equal(root.findOne((el) => el.textContent.includes('wrong-tok')), null);

      // Malformed bearer token in authForm surfaces error in authMsg while bodyGrid is hidden (P2-2).
      const tokInput = authBox?.findOne((el) => el.tagName === 'INPUT');
      const authForm = authBox?.findOne((el) => el.tagName === 'FORM');
      const authMsg = authBox?.findOne((el) => el.tagName === 'P');
      assert.ok(tokInput && authForm && authMsg);
      tokInput.value = 'bad token';
      authForm.dispatchEvent('submit');
      assert.ok(authMsg.textContent.toLowerCase().includes('token') || authMsg.textContent.includes('bearer'));
    } finally {
      unmount();
      boot.close();
    }
  });

  it('falls back seamlessly to legacy mode on /config.json 404, 204, empty stores[], and 200 text/html', async () => {
    let mode: '404' | '204' | 'empty' | 'html' = '404';
    const cfgSrv = await startServer((_req, res) => {
      if (mode === '404') return void (res.writeHead(404), res.end());
      if (mode === '204') return void (res.writeHead(204), res.end());
      if (mode === 'html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        return void res.end('<!doctype html><html><body>SPA</body></html>');
      }
      return sendJson(res, 200, { stores: [] });
    });

    for (const m of ['404', '204', 'empty', 'html'] as const) {
      mode = m;
      const res = await bootAutoStoreShell({
        baseUrl: cfgSrv.url,
        legacy: { useSharedWorker: false },
      });
      assert.equal(res.mode, 'legacy', `expected legacy fallback on ${m}`);
      assert.equal(res.config, null);
      res.close();
    }
  });

  it('exercises shell_boot.ts tryBootStaticDirectStore handoff (offline guard, 404 fallback, initial SSE refresh, live mount + commit)', async () => {
    let serveConfig = true;
    let sseRes: ServerResponse | null = null;
    const bump = { set: (_t: string) => {} };
    const hA = handlePrimitiveStoreRequest({
      storeId: 'primary',
      storeUid: 'uid-p',
      postText: 'Live via shell_boot',
      onSse: (res) => { sseRes = res; },
      bumpPostText: bump,
    });

    const srvA = await startServer(async (req, res, body, log) => {
      if (log.pathname === '/config.json') {
        if (!serveConfig) return void (res.writeHead(404), res.end());
        return sendJson(res, 200, {
          default_store: 'primary',
          stores: [{ id: 'primary', url: '/stores/primary', label: 'Primary' }],
        });
      }
      if (log.pathname.startsWith('/stores/primary/api/v1/')) {
        const sub = log.pathname.slice('/stores/primary/api/v1'.length);
        if (await hA(req, res, body, log, sub)) return;
      }
      sendJson(res, 404, {});
    });

    const hostFetch: typeof fetch = (input, init) => {
      const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      const target = urlStr.startsWith('/') ? `${srvA.url}${urlStr}` : urlStr;
      return fetch(target, init);
    };

    const { doc, root } = makeFakeDom();
    let disposeBoot: (() => void) | null = null;
    try {
      assert.equal(await tryBootStaticDirectStore({
        root: root as unknown as HTMLElement,
        baseUrl: srvA.url,
        doc: doc as unknown as Document,
        fetch: hostFetch,
        online: false,
      }), false);
      assert.equal(srvA.logs.length, 0);

      const hit = await tryBootStaticDirectStore({
        root: root as unknown as HTMLElement,
        baseUrl: srvA.url,
        doc: doc as unknown as Document,
        fetch: hostFetch,
        online: true,
        onBooted: (fn) => { disposeBoot = fn; },
      });
      assert.equal(hit, true);

      await waitFor(
        () => Boolean(root.findOne((el) => el.textContent.includes('Live via shell_boot'))),
        'renders direct post via shell_boot handoff',
      );

      // Composer submits via /api/v1/commit, then an isolated SSE store_event triggers debounced refresh on initial boot (P1-2).
      const compForm = root.findOne((el) => el.dataset['impDirectComposer'] === '1');
      const compInput = compForm?.findOne((el) => el.tagName === 'INPUT');
      assert.ok(compForm && compInput);
      compInput.value = 'Hello from shell_boot!';
      compForm.dispatchEvent('submit');
      await waitFor(() => srvA.logs.some((l) => l.pathname.endsWith('/api/v1/commit')), 'commit sent');
      await waitFor(
        () => Boolean(root.findOne((el) => el.textContent.includes('Updated via SSE commit'))),
        'composer commit rendered',
      );
      assert.ok(sseRes, 'initial boot SSE stream must be connected');
      bump.set('Isolated SSE Delta Refresh');
      sseRes.write('id: 44\nevent: store_event\ndata: {"seq":44,"kind":"node.put","actor":"human:alice","target":"post-1","payload":{},"created_at":202}\n\n');
      await waitFor(
        () => Boolean(root.findOne((el) => el.textContent.includes('Isolated SSE Delta Refresh'))),
        'initial boot SSE store_event refreshes DOM without commit',
      );
      assert.equal(srvA.logs.some((l) => hasForbiddenPath(l.pathname)), false);

      serveConfig = false;
      const miss = await tryBootStaticDirectStore({
        root: root as unknown as HTMLElement,
        baseUrl: srvA.url,
        doc: doc as unknown as Document,
        fetch: hostFetch,
        online: true,
      });
      assert.equal(miss, false);
    } finally {
      disposeBoot?.();
    }
  });
});

describe('loadStoreConfigJson fallback alignment', () => {
  it('recognizes default_store from imp /config.json', async () => {
    const srv = await startServer((_req, res) => {
      sendJson(res, 200, {
        default_store: 'secondary',
        stores: [
          { id: 'primary', url: '/stores/primary' },
          { id: 'secondary', url: '/stores/secondary' },
        ],
      });
    });
    const pool = new StoreConnectionPool();
    assert.ok(pool);
    const cfg = await loadStoreConfigJson({ baseUrl: srv.url });
    assert.deepEqual(cfg, {
      activeStoreId: 'secondary',
      stores: [
        { id: 'primary', url: '/stores/primary' },
        { id: 'secondary', url: '/stores/secondary' },
      ],
    });
  });
});
