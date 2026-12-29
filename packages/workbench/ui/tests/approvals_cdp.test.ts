// Headless Chrome CDP test for the Workbench global one-tap network/tool-access approval card
// and Tasks `Needs You` inline approval actions + nav badge (task-261).
// Covers 375x812, 443x862, and 1440x900 touch targets, 0px overflow on 200-char subdomain + long
// command, light/dark tokens, dialog non-occlusion, live SSE appear/resolve/cancel/reconnect,
// visibilitychange catch-up, multi-device 409, in-flight disable + error recovery, amend,
// composer focus preservation, and XSS/bidi-safe rendering.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type IncomingMessage, type Server, type ServerResponse, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SKIP_REASON = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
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
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      const list = listeners.get(method) ?? [];
      list.push(fn);
      listeners.set(method, list);
    },
    close() {
      ws.close();
    },
  };
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

function sendJson(res: ServerResponse, status: number, payload: unknown): void {
  const buf = Buffer.from(JSON.stringify(payload));
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': String(buf.length),
    'cache-control': 'no-store',
  });
  res.end(buf);
}

function makeApproval(id: string, overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id,
    node_version: 1,
    source_kind: 'inbox',
    kind: 'tool_access_request',
    inbox_kind: 'tool_access_request',
    blocked_kind: 'tool_access_request',
    attention_reason: 'decision',
    status: 'pending',
    agent: 'agent:worker-net',
    tool: 'run_shell_command',
    scope: 'net:api.example.com',
    action: 'net',
    target: 'api.example.com',
    domain: 'api.example.com',
    command: 'curl -fsSL https://api.example.com/v1/releases',
    reason: 'Fetch upstream release metadata to verify checksums.',
    ttl_secs: 1800,
    choices: ['allow_once', 'allow_session', 'amend', 'deny'],
    decision: null,
    grant_kind: null,
    one_shot: null,
    grant_id: null,
    expires_at: null,
    task_id: 'task-42',
    task_title: 'Sync release metadata',
    updated_ms: Date.now() - 5000,
    ...overrides,
  };
}

function buildShellHtml(): string {
  const compCss = readdirSync(resolve(REPO_ROOT, 'ui/components'))
    .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/ui/components/${f}">`)
    .join('\n');
  const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
    .join('\n');
const TASKS_TEST_PAGE = {
  id: 'tasks',
  title: 'Tasks',
  description: 'Open Tasks board and decision queue.',
  icon: 'check-square',
  nav: 'primary',
  navOrder: 30,
  defaultPriority: 20,
  mode: 'module',
  layout: 'split',
  widget: 'tasks.board',
  detailWidget: 'tasks.detail',
  detailTitle: 'Task',
  detailParam: 'task',
  params: ['task', 'tab', 'scope', 'focus', 'status', 'q'],
  paramDefaults: { status: 'all' },
  filterParams: ['tab', 'scope', 'status', 'q'],
  keepInactiveFilters: true,
  unwindParams: ['task', 'focus'],
  slash: 'tasks',
  slashArgParam: 'focus',
} as const;

  const inlineManifest = JSON.stringify({
    enabled: [
      {
        name: 'tasks',
        sha16: '0123456789abcdef',
        trust: 'first-party',
        ring: 'ring1a',
        entryUrl: '/plugin-assets/tasks/0123456789abcdef/ui/dist/index.js',
        styleUrls: ['/plugin-assets/tasks/0123456789abcdef/ui/tasks.css'],
        omnibox: { enabled: true },
        pages: [TASKS_TEST_PAGE],
      },
    ],
    disabled: [],
    attachmentSources: [],
  }).replace(/</g, '\\u003c');

  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
  <title>Workbench Approvals CDP</title>
  <link rel="stylesheet" href="/repo/ui/dist/theme.css">
  <link rel="stylesheet" href="/repo/ui/dist/boot.css">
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
  <script type="application/json" id="imp-mvp-plugins">${inlineManifest}</script>
</head>
<body>
  <div id="imp-root" data-imp-shell="mvp"></div>
  <script type="module">
    import { mountWorkbench, createMemoryUrlDriver } from '/repo/packages/workbench/ui/dist/index.js';
    window.__xss = 0;
    const root = document.getElementById('imp-root');
    const wb = mountWorkbench(root, {
      url: createMemoryUrlDriver('/?view=chat'),
      connectEvents: true,
      loadPlugins: true,
    });
    window.__wb = wb;
    window.__ready = true;
  </script>
</body>
</html>`;
}

describe('One-tap network/tool-access approval card & Tasks Needs You (CDP)', { skip: SKIP_REASON }, () => {
  let server: Server;
  let baseUrl = '';
  let chrome: ChildProcess;
  let cdp: CdpSession;
  let tmpDir = '';
  let sseSeq = 1;
  const sseClients = new Set<ServerResponse>();
  const pageErrors: string[] = [];
  const respondCalls: Array<{ id: string; body: Record<string, unknown> }> = [];
  const longDomain = `${'a'.repeat(50)}.${'b'.repeat(50)}.${'c'.repeat(50)}.${'d'.repeat(40)}.example.com`;
  const longCmd = `curl -fsSL https://${longDomain}/v1/artifacts/${'x'.repeat(180)} --header "Accept: application/json"`;

  let approvals: Array<Record<string, unknown>> = [];
  let holdRespondId: string | null = null;
  let releaseHeldRespond: (() => void) | null = null;
  let failRespondOnceId: string | null = null;
  let conflictRespondId: string | null = null;

  async function evalJs<T>(expression: string): Promise<T> {
    const r = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${expression} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r['exceptionDetails']) {
      throw new Error(`Runtime.evaluate failed: ${JSON.stringify(r['exceptionDetails'])}`);
    }
    return (r['result'] as { value?: T } | undefined)?.value as T;
  }

  async function waitFor(expr: string, label: string, timeoutMs = 8000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await evalJs<boolean>(`return Boolean(${expr});`)) return;
      await new Promise((r) => setTimeout(r, 35));
    }
    const diag = await evalJs<unknown>(`return {
      cardHidden: document.getElementById('imp-wb-approval')?.hidden,
      cardId: document.getElementById('imp-wb-approval')?.dataset?.approvalId,
      toasts: [...document.querySelectorAll('imp-toast')].map((t) => t.textContent?.trim()),
      tasksApprovals: [...document.querySelectorAll('.imp-tasks-approval')].map((e) => e.dataset.approvalId),
      view: window.__wb?.params?.peek?.()?.view,
    };`);
    throw new Error(`timeout waiting for ${label}: ${JSON.stringify(diag)}`);
  }

  async function waitSse(): Promise<void> {
    const deadline = Date.now() + 5000;
    while (sseClients.size === 0 && Date.now() < deadline) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.ok(sseClients.size > 0, 'expected active /api/events SSE client');
  }

  async function emitStoreEvent(kind: string, target: string, payload: Record<string, unknown>): Promise<void> {
    await waitSse();
    const seq = ++sseSeq;
    const frame = `id: ${seq}\nevent: store_event\ndata: ${JSON.stringify({
      seq,
      kind,
      actor: 'human:owner',
      target,
      payload,
      created_at: Date.now(),
    })}\n\n`;
    for (const c of sseClients) c.write(frame);
  }

  async function maybeShot(name: string): Promise<void> {
    const dir = process.env['IMP_SHOT_DIR'];
    if (!dir) return;
    mkdirSync(dir, { recursive: true });
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(dir, name), Buffer.from(String(shot['data']), 'base64'));
  }

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    assert.ok(longDomain.length >= 200, `expected >=200-char domain, got ${longDomain.length}`);
    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-wb-approvals-cdp-'));
    approvals = [
      makeApproval('inbox_aod1', {
        domain: longDomain,
        target: longDomain,
        scope: `net:${longDomain}`,
        command: longCmd,
      }),
    ];

    server = createServer(async (req, res) => {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = url.pathname;
      if (p === '/') {
        const html = Buffer.from(buildShellHtml());
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(html.length) });
        res.end(html);
        return;
      }
      if (p.startsWith('/assets/ui/')) {
        const rel = decodeURIComponent(p.slice('/assets/'.length));
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          pageErrors.push(`404 ${p}`);
          res.writeHead(404);
          res.end('not found');
          return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/plugin-assets/tasks/0123456789abcdef/')) {
        const rel = decodeURIComponent(p.slice('/plugin-assets/tasks/0123456789abcdef/'.length));
        const abs = resolve(REPO_ROOT, 'packages/tasks', rel);
        if (!abs.startsWith(resolve(REPO_ROOT, 'packages/tasks') + '/') || !existsSync(abs)) {
          pageErrors.push(`404 ${p}`);
          res.writeHead(404);
          res.end('not found');
          return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        const rel = decodeURIComponent(p.slice('/repo/'.length));
        const abs = resolve(REPO_ROOT, rel);
        if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
          pageErrors.push(`404 ${p}`);
          res.writeHead(404);
          res.end('not found');
          return;
        }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(`event: hello\ndata: ${JSON.stringify({
          store_uid: 'cdp-approvals-1',
          schema_version: 1,
          head_seq: sseSeq,
          events_floor_seq: 0,
        })}\n\n`);
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (p === '/api/inbox' && req.method === 'GET') {
        sendJson(res, 200, {
          ok: true,
          store_id: 'default',
          pending_count: approvals.length,
          by_kind: { tool_access_request: approvals.length },
          count: approvals.length,
          items: approvals,
        });
        return;
      }
      const respondMatch = p.match(/^\/api\/inbox\/([^/]+)\/respond$/);
      if (respondMatch && req.method === 'POST') {
        const id = decodeURIComponent(respondMatch[1]!);
        const body = JSON.parse((await readBody(req)) || '{}') as Record<string, unknown>;
        respondCalls.push({ id, body });
        if (holdRespondId === id) {
          holdRespondId = null;
          await new Promise<void>((r) => { releaseHeldRespond = r; });
        }
        if (failRespondOnceId === id) {
          failRespondOnceId = null;
          sendJson(res, 503, { error: 'Temporary network failure' });
          return;
        }
        if (conflictRespondId === id) {
          conflictRespondId = null;
          approvals = approvals.filter((a) => a['id'] !== id);
          sendJson(res, 409, { error: `inbox node '${id}' is already resolved` });
          return;
        }
        const existing = approvals.find((a) => a['id'] === id);
        if (!existing) {
          sendJson(res, 409, { error: `inbox node '${id}' is already resolved` });
          return;
        }
        approvals = approvals.filter((a) => a['id'] !== id);
        const decision = String(body['decision'] ?? 'deny');
        const amended = decision === 'amend' && typeof body['amended_target'] === 'string'
          ? body['amended_target'].trim().toLowerCase()
          : null;
        const item = {
          ...existing,
          status: decision === 'deny' ? 'denied' : 'approved',
          decision,
          ...(amended ? { domain: amended, target: amended, scope: `net:${amended}` } : {}),
          grant_id: decision === 'deny' ? null : `grant-${id}`,
          grant_kind: decision === 'deny' ? null : (decision === 'allow_once' ? 'once' : 'session'),
          one_shot: decision === 'deny' ? null : decision === 'allow_once',
          expires_at: decision === 'deny' ? null : Date.now() + 1_800_000,
        };
        sendJson(res, 200, { ok: true, store_id: 'default', item });
        return;
      }
      if (p === '/api/tasks/summary') {
        const n = approvals.length;
        const hasLinked = approvals.some((a) => a['task_id'] === 'task-42');
        const dec = (hasLinked ? 1 : 0) + approvals.filter((a) => a['task_id'] !== 'task-42').length;
        sendJson(res, 200, {
          ok: true,
          store_id: 'default',
          preset: 'in_progress',
          count: 1,
          hidden: false,
          display: '1',
          tone: 'accent',
          cap: 99,
          aria_label: 'Tasks · 1 in progress',
          in_progress_count: 1,
          blocked_count: 0,
          needs_decision_count: n,
          attention_count: n,
          pending_tool_access_count: n,
          proposal_count: 0,
          active_count: 1,
          open_count: 1,
          total: 1,
          truncated: false,
          needs_you_counts: { decision: dec, review: 0, triage: 0, stalled: 0, total: dec },
          stage_counts: { blocked: 0, in_progress: 1, in_review: 0, approved: 0, todo: 0, done: 0 },
          running_count: 1,
          done_30m_count: 0,
          done_24h_count: 0,
        });
        return;
      }
      if (p === '/api/tasks/pipeline' && req.method === 'GET') {
        sendJson(res, 200, {
          ok: true,
          store_id: 'default',
          window: '24h',
          now_ms: Date.now(),
          summary: { active_wip: 1, queued: 0, working: 1, in_review: 0, in_flight: 1, approved: 0, submitted: 0, landed_in_window: 0 },
          stages: [],
          lane_health: {},
          items: [
            {
              id: 'task-42',
              title: 'Sync release metadata',
              stage: 'working',
              raw_status: 'in_progress',
              status: 'in_progress',
              priority: 1,
              tags: [],
            },
          ],
        });
        return;
      }
      if (p === '/api/tasks' && req.method === 'GET') {
        const linked = approvals.find((a) => a['task_id'] === 'task-42');
        sendJson(res, 200, {
          ok: true,
          store_id: 'default',
          tasks: [
            {
              id: 'task-42',
              title: 'Sync release metadata',
              status: 'in_progress',
              priority: 1,
              version: 1,
              updated_at: Date.now() - 10_000,
              attention: linked
                ? {
                    reason: 'decision',
                    ask: `Network access: ${String(linked['domain'] ?? '')}`,
                    unblocks_count: 0,
                    since_ms: Number(linked['updated_ms'] ?? Date.now()),
                    inline_actions: ['allow_once', 'allow_session', 'deny'],
                  }
                : null,
            },
          ],
          total: 1,
          next_cursor_ts: null,
          next_cursor_id: null,
          proposals: [],
          triage_items: [],
          inbox_items: [],
          pending_approvals: approvals,
          pending_tool_access_count: approvals.length,
          dag_epoch: sseSeq,
        });
        return;
      }
      if (p === '/api/tasks/task-42' && req.method === 'GET') {
        sendJson(res, 200, {
          ok: true,
          store_id: 'default',
          task: { id: 'task-42', title: 'Sync release metadata', status: 'in_progress', priority: 1, version: 1, updated_at: Date.now() - 10_000 },
          ancestors: [],
          children: [],
          origins: [],
          prerequisites: [],
          readiness: { ready: true, unblocks_count: 0 },
          timeline: [],
        });
        return;
      }
      if (p === '/api/settings') {
        sendJson(res, 200, {
          file: { path: 'config.toml', exists: true, mtimeMs: 0, overrideCount: 0 },
          sections: [],
          pendingRestartKeys: [],
          allowRestart: false,
        });
        return;
      }
      if (p === '/api/mvp/plugins') {
        sendJson(res, 200, {
          enabled: [{
            name: 'tasks',
            sha16: '0123456789abcdef',
            trust: 'first-party',
            ring: 'ring1a',
            entryUrl: '/plugin-assets/tasks/0123456789abcdef/ui/dist/index.js',
            styleUrls: ['/plugin-assets/tasks/0123456789abcdef/ui/tasks.css'],
            omnibox: { enabled: true },
            pages: [
              {
                id: 'tasks',
                title: 'Tasks',
                description: 'Open Tasks board and decision queue.',
                icon: 'check-square',
                nav: 'primary',
                navOrder: 30,
                defaultPriority: 20,
                mode: 'module',
                layout: 'split',
                widget: 'tasks.board',
                detailWidget: 'tasks.detail',
                detailTitle: 'Task',
                detailParam: 'task',
                params: ['task', 'tab', 'scope', 'focus', 'status', 'q'],
                paramDefaults: { status: 'all' },
                filterParams: ['tab', 'scope', 'status', 'q'],
                keepInactiveFilters: true,
                unwindParams: ['task', 'focus'],
                slash: 'tasks',
                slashArgParam: 'focus',
              },
            ],
          }],
          disabled: [],
          attachmentSources: [],
        });
        return;
      }
      if (p === '/api/auth/status') {
        sendJson(res, 200, { authenticated: true });
        return;
      }
      if (p === '/sw.js') {
        res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'cache-control': 'no-store' });
        res.end('');
        return;
      }
      sendJson(res, 200, { ok: true, items: [], agents: [], threads: [], messages: [] });
    });

    await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--remote-debugging-port=0',
        `--user-data-dir=${join(tmpDir, 'profile')}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 15_000);
      chrome.stderr?.on('data', (d: Buffer) => {
        buf += d.toString('utf8');
        const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      chrome.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited (${code}): ${buf}`)); });
    });
    const browserCdp = await openCdp(wsUrl);
    const { targetId } = (await browserCdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string };
    const origin = new URL(wsUrl).origin.replace('ws://', 'http://');
    const targets = (await (await fetch(`${origin}/json/list`)).json()) as Array<{ id: string; webSocketDebuggerUrl: string }>;
    const pageTarget = targets.find((t) => t.id === targetId);
    assert.ok(pageTarget?.webSocketDebuggerUrl);
    browserCdp.close();

    cdp = await openCdp(pageTarget.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p['exceptionDetails'] ?? p)));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') pageErrors.push(`console.error:${JSON.stringify(p['args'])}`);
    });
    cdp.on('Log.entryAdded', (p) => {
      const e = p['entry'] as { level?: string; source?: string; text?: string; url?: string } | undefined;
      if (e?.level === 'error') {
        const u = e.url ?? '';
        if (e.source === 'network' && u.includes('/api/inbox/') && u.includes('/respond')) return;
        pageErrors.push(`log:${e.text ?? ''} (${u})`);
      }
    });
  });

  after(async () => {
    try { cdp?.close(); } catch { /* ignore */ }
    for (const c of sseClients) { try { c.end(); } catch { /* ignore */ } }
    try { server?.close(); } catch { /* ignore */ }
    if (chrome && chrome.exitCode === null) {
      chrome.kill('SIGKILL');
      await new Promise((r) => chrome.once('exit', r));
    }
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  it('passes responsive geometry, focus preservation, XSS/bidi, SSE, 409, error recovery, amend & Tasks Needs You', async () => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`window.__ready && document.getElementById('imp-wb-approval')?.hidden === false`, 'cold-load approval card');
    await waitFor(
      `document.querySelector('[data-slot-id="tasks"] imp-badge[data-part="secondary-count"]')?.hidden !== false`,
      'Tasks nav keeps secondary attention badge hidden on cold load (Brief owns attention badge)',
    );
    await waitSse();

    // 1. Check 375x812, 443x862, and 1440x900 geometry, >=44px touch targets, 0px overflow, above bottombar.
    for (const [width, height, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await evalJs(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      for (const expanded of [false, true]) {
        const g = await evalJs<{
          docSw: number; docCw: number; cardSw: number; cardCw: number;
          left: number; right: number; bottom: number; top: number; bbTop: number;
          btns: Array<{ d: string; w: number; h: number }>;
          cmdSw: number; cmdCw: number;
          zIndex: string;
        }>(`
          const card = document.getElementById('imp-wb-approval');
          const dom = card.querySelector('[data-part="domain"]');
          if ((dom.dataset.expanded === 'true') !== ${expanded}) dom.click();
          await new Promise((r) => requestAnimationFrame(r));
          const cr = card.getBoundingClientRect();
          const bb = document.getElementById('pane-bottombar').getBoundingClientRect();
          const cmd = card.querySelector('[data-part="command"]');
          const btns = [...card.querySelectorAll('[data-part="actions"] > imp-button')].map((b) => {
            const r = b.getBoundingClientRect();
            return { d: b.dataset.decision, w: r.width, h: r.height };
          });
          return {
            docSw: document.documentElement.scrollWidth,
            docCw: document.documentElement.clientWidth,
            cardSw: card.scrollWidth,
            cardCw: card.clientWidth,
            left: cr.left, right: cr.right, top: cr.top, bottom: cr.bottom,
            bbTop: bb.top,
            btns,
            cmdSw: cmd.scrollWidth, cmdCw: cmd.clientWidth,
            zIndex: getComputedStyle(card).zIndex,
          };
        `);
        const tag = `${width}x${height} expanded=${expanded}`;
        assert.ok(g.docSw <= g.docCw, `${tag}: doc overflow ${g.docSw} > ${g.docCw}`);
        assert.ok(g.cardSw <= g.cardCw + 1, `${tag}: card overflow ${g.cardSw} > ${g.cardCw}`);
        assert.ok(g.cmdSw <= g.cmdCw + 1, `${tag}: cmd overflow ${g.cmdSw} > ${g.cmdCw}`);
        assert.ok(g.left >= 0 && g.right <= width + 0.5, `${tag}: card bounds ${g.left}..${g.right}`);
        assert.ok(g.bottom <= g.bbTop + 0.5, `${tag}: card overlaps bottombar (${g.bottom} > ${g.bbTop})`);
        assert.equal(g.zIndex, '20', `${tag}: uses --imp-z-float`);
        assert.equal(g.btns.length, 3, tag);
        for (const b of g.btns) {
          assert.ok(b.h >= 44 && b.w >= 44, `${tag}: button ${b.d} touch target ${b.w}x${b.h}`);
        }
        if (!expanded) await maybeShot(`wb-approval-${width}x${height}.png`);
      }
      await evalJs(`const d = document.querySelector('#imp-wb-approval [data-part="domain"]'); if (d.dataset.expanded === 'true') d.click();`);
    }

    // 2. Light/dark theme tokens & dialog non-occlusion.
    const themeAndModal = await evalJs<{ darkBg: string; lightBg: string; hiddenUnderDialog: string; hitsDialog: boolean; restored: string }>(`
      const card = document.getElementById('imp-wb-approval');
      const darkBg = getComputedStyle(card).backgroundColor;
      document.documentElement.dataset.scheme = 'light';
      await new Promise((r) => requestAnimationFrame(r));
      const lightBg = getComputedStyle(card).backgroundColor;
      document.documentElement.dataset.scheme = 'dark';
      const dlg = document.createElement('dialog');
      dlg.textContent = 'Modal body';
      document.body.appendChild(dlg);
      dlg.showModal();
      await new Promise((r) => requestAnimationFrame(r));
      const hiddenUnderDialog = getComputedStyle(card).visibility;
      const dr = dlg.getBoundingClientRect();
      const hit = document.elementFromPoint(dr.left + dr.width / 2, dr.top + dr.height / 2);
      const hitsDialog = hit === dlg;
      dlg.close();
      dlg.remove();
      await new Promise((r) => requestAnimationFrame(r));
      return { darkBg, lightBg, hiddenUnderDialog, hitsDialog, restored: getComputedStyle(card).visibility };
    `);
    assert.notEqual(themeAndModal.darkBg, themeAndModal.lightBg, 'honors light/dark --imp-surface-overlay');
    assert.equal(themeAndModal.hiddenUnderDialog, 'hidden');
    assert.equal(themeAndModal.hitsDialog, true);
    assert.equal(themeAndModal.restored, 'visible');

    // 3. Composer focus preservation during live SSE `tool_access.requested` + XSS/bidi item + queue counter.
    const focused = await evalJs<boolean>(`
      const inp = document.querySelector('imp-omnibox [data-part="input"], imp-omnibox textarea, imp-omnibox input');
      if (!inp) return false;
      inp.focus();
      inp.value = 'drafting message';
      if (typeof inp.setSelectionRange === 'function') {
        inp.setSelectionRange(3, 8);
      } else {
        const node = inp.firstChild;
        if (node) {
          const r = document.createRange();
          r.setStart(node, 3);
          r.setEnd(node, 8);
          const sel = window.getSelection();
          sel.removeAllRanges();
          sel.addRange(r);
        }
      }
      window.__focusedInp = inp;
      return document.activeElement === inp;
    `);
    assert.equal(focused, true, 'omnibox input focused');

    const xssPayload = '<img src=x onerror="window.__xss=1"><script>window.__xss=2</script>';
    approvals = [
      makeApproval('inbox_aod_xss', {
        domain: `${xssPayload}.example.com`,
        target: `${xssPayload}.example.com`,
        scope: `net:${xssPayload}.example.com`,
        command: `curl ${xssPayload} \u202E`,
        reason: `Why ${xssPayload}\u200B`,
        agent: `agent:bot\u202E`,
        task_id: null,
        task_title: null,
        ttl_secs: 900,
      }),
      ...approvals,
    ];
    await emitStoreEvent('tool_access.requested', 'inbox_aod_xss', { inbox_node_id: 'inbox_aod_xss' });
    await waitFor(
      `document.querySelector('#imp-wb-approval [data-part="queue-count"]')?.textContent === '1 of 2'`,
      'SSE appear queue 1 of 2',
    );
    const focusAfter = await evalJs<{ same: boolean; val: string; s: number; e: number; activeId: string }>(`
      const inp = window.__focusedInp;
      const sel = window.getSelection();
      return {
        same: document.activeElement === inp,
        val: inp.value,
        s: typeof inp.selectionStart === 'number' ? inp.selectionStart : (sel?.anchorOffset ?? -1),
        e: typeof inp.selectionEnd === 'number' ? inp.selectionEnd : (sel?.focusOffset ?? -1),
        activeId: document.getElementById('imp-wb-approval').dataset.approvalId,
      };
    `);
    assert.deepEqual(focusAfter, { same: true, val: 'drafting message', s: 3, e: 8, activeId: 'inbox_aod1' });

    // Step to XSS card and verify strict textContent + escaped bidi + zero injected nodes + overlay preserved on sessionBtn.
    await evalJs(`document.querySelector('#imp-wb-approval [data-part="next"]').click();`);
    const xssCheck = await evalJs<{
      count: string; xss: number; imgs: number; scripts: number;
      domText: string; cmdText: string; reasonText: string; agentText: string;
      sessionText: string; hasOverlay: boolean;
    }>(`
      const card = document.getElementById('imp-wb-approval');
      const sBtn = card.querySelector('[data-decision="allow_session"]');
      return {
        count: card.querySelector('[data-part="queue-count"]').textContent,
        xss: window.__xss,
        imgs: card.querySelectorAll('img').length,
        scripts: card.querySelectorAll('script').length,
        domText: card.querySelector('[data-part="domain"]').textContent,
        cmdText: card.querySelector('[data-part="command"]').textContent,
        reasonText: card.querySelector('[data-part="reason"]').textContent,
        agentText: card.querySelector('[data-part="agent"]').textContent,
        sessionText: sBtn.textContent.trim(),
        hasOverlay: Boolean(sBtn.querySelector(':scope > [data-part="overlay"]')),
      };
    `);
    assert.equal(xssCheck.count, '2 of 2');
    assert.equal(xssCheck.xss, 0);
    assert.equal(xssCheck.imgs, 0);
    assert.equal(xssCheck.scripts, 0);
    assert.ok(xssCheck.domText.includes(xssPayload));
    assert.ok(xssCheck.cmdText.includes('\\u{202E}'));
    assert.ok(xssCheck.reasonText.includes('\\u{200B}'));
    assert.equal(xssCheck.agentText, '@bot\\u{202E}');
    assert.equal(xssCheck.sessionText, 'Allow 15m');
    assert.equal(xssCheck.hasOverlay, true);

    // 4. 0ms optimistic dismiss + working toast -> transient 503 rollback (restores card, morphs toast to Retry).
    holdRespondId = 'inbox_aod_xss';
    failRespondOnceId = 'inbox_aod_xss';
    const frame0 = await evalJs<{ id: string | undefined; tone: string | null; dur: number | null; msg: string }>(`
      document.querySelector('#imp-wb-approval [data-decision="allow_once"]').click();
      const t = [...document.querySelectorAll('imp-toast')].filter((el) => !el.dismissed).at(-1) ?? null;
      window.__apWorkToast = t;
      return {
        id: document.getElementById('imp-wb-approval')?.dataset.approvalId,
        tone: t?.getAttribute('tone') ?? null,
        dur: t ? t.duration : null,
        msg: t?.message ?? '',
      };
    `);
    assert.equal(frame0.id, 'inbox_aod1', 'approval dismisses at 0ms before POST settles');
    assert.equal(frame0.tone, 'info');
    assert.equal(frame0.dur, 0);
    assert.match(frame0.msg, /^Allowing .* once\u2026$/);
    while (!releaseHeldRespond) await new Promise((r) => setTimeout(r, 15));
    releaseHeldRespond();
    releaseHeldRespond = null;
    await waitFor(
      `document.getElementById('imp-wb-approval')?.dataset.approvalId === 'inbox_aod_xss' && [...document.querySelectorAll('imp-toast')].some((t) => t.textContent?.includes('Could not send approval'))`,
      '503 rollback and error toast',
    );
    const reenabled = await evalJs<{ id: string; ok: boolean; hasRetry: boolean; sameToast: boolean }>(`
      const errT = [...document.querySelectorAll('imp-toast')].find((t) => t.textContent?.includes('Could not send approval'));
      return {
        id: document.getElementById('imp-wb-approval').dataset.approvalId,
        ok: [...document.querySelectorAll('#imp-wb-approval [data-part="actions"] > imp-button')].every((b) => !b.disabled),
        hasRetry: [...document.querySelectorAll('imp-toast')].some((t) => t.textContent?.includes('Retry')),
        sameToast: errT === window.__apWorkToast,
      };
    `);
    assert.deepEqual(reenabled, { id: 'inbox_aod_xss', ok: true, hasRetry: true, sameToast: true });

    // 5. Multi-device 409 race -> dismisses cleanly + "Already resolved" toast.
    conflictRespondId = 'inbox_aod_xss';
    await evalJs(`document.querySelector('#imp-wb-approval [data-decision="allow_once"]').click();`);
    await waitFor(
      `document.getElementById('imp-wb-approval')?.dataset.approvalId === 'inbox_aod1' && [...document.querySelectorAll('imp-toast')].some((t) => t.textContent?.includes('Already resolved'))`,
      '409 dismiss + Already resolved toast',
    );

    // 6. Click linked task -> navigates to Tasks view; verify Needs You inline approval & geometry across viewports.
    await evalJs(`document.querySelector('#imp-wb-approval [data-part="task-link"]').click();`);
    await waitFor(`window.__wb.params.peek().view === 'tasks' && window.__wb.params.peek().task === 'task-42'`, 'navigate to linked task');
    await evalJs(`window.__wb.setParams({ view: 'tasks', task: '', tab: 'pipeline' });`);
    await waitFor(`Boolean(document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod1"]'))`, 'Tasks Needs You approval');
    for (const [width, height, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await evalJs(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const tg = await evalJs<{ docSw: number; docCw: number; dup: number; btns: Array<{ d: string; w: number; h: number }> }>(`
        const box = document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod1"]');
        return {
          docSw: document.documentElement.scrollWidth,
          docCw: document.documentElement.clientWidth,
          dup: document.querySelectorAll('[data-inbox-id="inbox_aod1"]').length,
          btns: [...box.querySelectorAll('[data-part="actions"] > imp-button')].map((b) => {
            const r = b.getBoundingClientRect();
            return { d: b.dataset.decision, w: r.width, h: r.height };
          }),
        };
      `);
      assert.ok(tg.docSw <= tg.docCw, `tasks ${width}x${height} overflow ${tg.docSw} > ${tg.docCw}`);
      assert.equal(tg.dup, 0, 'attached approval not duplicated as standalone card');
      for (const b of tg.btns) {
        assert.ok(b.h >= 44 && b.w >= 44, `tasks ${width}x${height} button ${b.d} ${b.w}x${b.h}`);
      }
      if (width === 443 || width === 1440) await maybeShot(`tasks-approval-${width}x${height}.png`);
    }

    // 7. Approve inline from Tasks Needs You -> removes from BOTH Tasks & Workbench, clears nav badge.
    await evalJs(`document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod1"] [data-decision="allow_session"]').click();`);
    await waitFor(
      `!document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod1"]') && document.getElementById('imp-wb-approval')?.hidden === true`,
      'inline Tasks approval clears both surfaces',
    );
    await waitFor(
      `document.querySelector('[data-slot-id="tasks"] imp-badge[data-part="secondary-count"]')?.hidden === true`,
      'Tasks nav attention badge clears',
    );
    assert.deepEqual(respondCalls.at(-1)?.body['decision'], 'allow_session');

    // 8. Live SSE `tool_access.resolved` clears both surfaces; `node.put` cancelled clears; reconnect `hello` catches up; `amend` works.
    approvals = [makeApproval('inbox_aod_remote', { domain: 'remote.example.org', target: 'remote.example.org', scope: 'net:remote.example.org', task_id: null, task_title: null })];
    await emitStoreEvent('tool_access.requested', 'inbox_aod_remote', { inbox_node_id: 'inbox_aod_remote' });
    await waitFor(
      `document.getElementById('imp-wb-approval')?.dataset.approvalId === 'inbox_aod_remote' && Boolean(document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod_remote"]'))`,
      'remote approval appears in both surfaces',
    );
    approvals = [];
    await emitStoreEvent('tool_access.resolved', 'inbox_aod_remote', { inbox_node_id: 'inbox_aod_remote', status: 'approved', decision: 'allow_once' });
    await waitFor(
      `document.getElementById('imp-wb-approval')?.hidden === true && !document.querySelector('.imp-tasks-approval[data-approval-id="inbox_aod_remote"]')`,
      'remote SSE resolve clears both surfaces',
    );

    // Reconnect catch-up (drop SSE stream after adding a pending item) + `amend`.
    approvals = [makeApproval('inbox_aod_amend', { domain: '*.pkg.example.net', target: '*.pkg.example.net', scope: 'net:*.pkg.example.net', ttl_secs: 7200 })];
    for (const c of [...sseClients]) c.end();
    await waitFor(`document.getElementById('imp-wb-approval')?.dataset.approvalId === 'inbox_aod_amend'`, 'SSE reconnect catch-up', 12_000);
    await evalJs(`
      const card = document.getElementById('imp-wb-approval');
      card.querySelector('[data-part="amend"]').open = true;
      card.querySelector('[data-part="amend-input"]').value = 'sub.pkg.example.net';
      card.querySelector('[data-decision="amend"]').click();
    `);
    await waitFor(
      `document.getElementById('imp-wb-approval')?.hidden === true && [...document.querySelectorAll('imp-toast')].some((t) => t.textContent?.includes('Allowed sub.pkg.example.net for 2h'))`,
      'amend dismiss + toast',
    );
    assert.equal(respondCalls.at(-1)?.body['decision'], 'amend');
    assert.equal(respondCalls.at(-1)?.body['amended_target'], 'sub.pkg.example.net');

    // visibilitychange catch-up + cancelled node.put clears.
    approvals = [makeApproval('inbox_aod_cancel', { domain: 'cancel.example.org', target: 'cancel.example.org', scope: 'net:cancel.example.org' })];
    await evalJs(`document.dispatchEvent(new Event('visibilitychange'));`);
    await waitFor(`document.getElementById('imp-wb-approval')?.dataset.approvalId === 'inbox_aod_cancel'`, 'visibilitychange catch-up');
    approvals = [];
    await emitStoreEvent('node.put', 'inbox_aod_cancel', {
      id: 'inbox_aod_cancel',
      tags: ['inbox', 'status:cancelled'],
      owner: 'agent:worker-net',
      version: 2,
      body: { kind: 'tool_access_request', inbox_kind: 'tool_access_request', status: 'cancelled' },
    });
    await waitFor(`document.getElementById('imp-wb-approval')?.hidden === true`, 'cancelled node.put clears card');

    assert.equal(await evalJs<number>(`return window.__xss;`), 0);
    assert.deepEqual(pageErrors, [], `unexpected page/console/HTTP errors: ${pageErrors.join('; ')}`);
  });
});
