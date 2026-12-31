// Real-server headless CDP suite for Chief of Staff Brief (/?view=brief):
// - Cold / defaults to chat, 0 eager brief.js/brief_detail.js or /api/brief GETs,
//   primary nav slot 2 (chat -> brief -> drafts -> tasks -> flywheel), Decide-only badge (hidden at 0).
// - Strictly two collapsible sections (Waiting on me, then Needs attention) with zero status-bar/Know/In-motion chrome;
//   p=2 decision always renders above p=1 triage/blocked.
// - Unified readable decision cards at 375x812, 443x862, 1024x768, 1440x900 (LTR & RTL, 100% & 125% scale):
//   unclamped wrapping desktop / 2-line-clamped mobile cards (<= 260px), 20-24px badges, >= 44x44px non-overlapping coarse hit boxes,
//   >= 65% mobile / >= 75% desktop content height, 0px overflow, CLS <= 0.01, frame-0 peekPage SWR.
// - 0 ms labeled actions (<= 3 per card, zero unlabeled icon-only buttons):
//   Accept/Reject/Clear wait/Hide/Snooze + in-place morphing toast + Undo,
//   one-way <imp-confirm-gate> (cancel & confirm), 500/409/403/offline rollback,
//   Snooze <imp-menu> symmetric open/close (inner <imp-icon> re-tap, 3rd reopen, outside tap, Escape,
//   selection, aria-expanded, focus restore, 0 stuck inert/scroll-lock).
// - Overhauled split detail: full wrapped title, provenance, packet + action zone + draft-fill option chips
//   + inline IME-safe per-item-draft reply form ABOVE <imp-markdown> thread context (plain-text for approval,
//   marked waiting messages), SSE preserveDom, omnibox reply, cross-section j/k & auto-advance, and 401 wipe.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer as createHttpServer, type Server as HttpServer, type ServerResponse } from 'node:http';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { CLS_OBSERVER_INIT_JS } from '../../../../clients/web/tests/density_audit.ts';
import { dsRead, dsReadNode, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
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
  const listeners = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: { message?: string } };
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
  return {
    send: (method, params) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, ...(params ? { params } : {}) }));
    }),
    on: (method, fn) => {
      let set = listeners.get(method);
      if (!set) listeners.set(method, (set = new Set()));
      set.add(fn);
      return () => { set!.delete(fn); };
    },
    close: () => { try { ws.close(); } catch { /* ignore */ } },
  };
}

function makeRichFixture(now: number, overrides: Record<string, unknown> = {}): Record<string, unknown> {
  const ov = (id: string) => [
    { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
    { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
  ];
  return {
    ok: true,
    schema_version: 1,
    store_id: 'default',
    viewer_principal: 'human:owner',
    now_ms: now,
    head_seq: 50,
    state_version: 1,
    watermark: { first_visit: false, caught_up_at_ms: now - 7_200_000, caught_up_seq: 20, since_ms: now - 7_200_000, since_seq: 20, can_undo: false },
    plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
    decide_count: 3,
    decide_truncated: false,
    snoozed_count: 0,
    dismissed_count: 0,
    next_expiry_ms: null,
    decide: [
      // Raw server order puts p=1 triage BEFORE p=2 decision; Brief UI must render Waiting on me first.
      {
        id: 'triage:binding:b-9',
        revision: 'r1:3333000000000003',
        kind: 'triage',
        source: 'flywheel',
        priority: 1,
        blocks_count: 0,
        since_ms: now - 300_000,
        age_ms: 300_000,
        title: 'Issue 142 from manual intake',
        summary: 'Retry flaky upload fixture',
        route: '/?view=flywheel&focus=b-9',
        links: { binding_id: 'b-9' },
        actions: [
          { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-9/accept', body: { expected_revision: 'rev-1' }, primary: true },
          ...ov('triage:binding:b-9'),
        ],
        detail: { external_url: 'https://example.com/issues/142', source_kind: 'manual' },
      },
      {
        id: 'approval:inbox:inb-1',
        revision: 'r1:1111000000000001',
        kind: 'approval',
        source: 'inbox',
        priority: 1,
        blocks_count: 2,
        since_ms: now - 900_000,
        age_ms: 900_000,
        title: 'Allow git push on repo-alpha',
        summary: 'Push release tag v1.2.0',
        route: '/?view=chat',
        links: { inbox_id: 'inb-1' },
        actions: [
          {
            id: 'allow_once', label: 'Allow', door: 'one_way', method: 'POST',
            path: '/api/inbox/inb-1/respond', body: { decision: 'allow_once' }, primary: true,
            confirm: { title: 'Allow git push?', message: 'Grants one-time push access.', confirm_label: 'Allow once' },
          },
          ...ov('approval:inbox:inb-1'),
        ],
        detail: { tool: 'run_shell_command', command: 'git push origin v1.2.0', target: 'repo-alpha' },
      },
      {
        id: 'decision:task:t-10',
        revision: 'r1:2222000000000002',
        kind: 'decision',
        source: 'tasks',
        priority: 2,
        blocks_count: 0,
        since_ms: now - 600_000,
        age_ms: 600_000,
        title: 'Choose channel prefix syntax',
        summary: 'Pick default prefix for routing',
        options: ['>ch', '#ch'],
        default_option: '>ch',
        route: '/?view=tasks&task=t-10',
        links: { task_id: 't-10', thread_id: 'th-10', channel: 'main' },
        reply_target: { method: 'POST', path: '/api/reply', field: 'body', thread_id: 'th-10', node_id: 't-10', channel: 'main', source_view: 'brief' },
        actions: [
          { id: 'opt_0', label: 'Yes', door: 'two_way', method: 'POST', path: '/api/tasks/t-10/decide', body: { choice: '>ch' }, primary: true },
          { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true },
          ...ov('decision:task:t-10'),
        ],
        detail: { decision: { question: 'Use >ch as default?', recommendation: '>ch' }, latest_message: 'Waiting on your prefix pick.' },
      },
    ],
    know: {
      narrative: {
        id: 'bn-1', version: 1, summary: 'Two navigation slices shipped cleanly; one quota pool is tight.',
        highlights: ['Nav drag-and-drop verified', 'Slot A dropped to 12% remaining'],
        author: 'agent:cos', as_of_ms: now - 120_000,
      },
      shipped_count: 2,
      shipped: [{
        id: 'shipped:goal:g-1', kind: 'goal', title: 'Navigation polish', count: 2, latest_at_ms: now - 1_800_000,
        route: '/?view=tasks&task=g-1',
        items: [
          { id: 's-1', kind: 'task', title: 'Nav reorder', at_ms: now - 2_000_000, change_ref: 'pr/10', route: '/?view=tasks&task=s-1' },
          { id: 's-2', kind: 'task', title: 'Escape clears filters', at_ms: now - 1_800_000, change_ref: 'pr/11', route: '/?view=tasks&task=s-2' },
        ],
      }],
      heads_up: [{
        id: 'heads_up:quota:slot-a', revision: 'r1:4444000000000004', kind: 'quota', source: 'models', severity: 'warn',
        title: 'Quota tight on Slot A', summary: '12% remaining in 5h window', at_ms: now - 400_000,
        route: '/?view=quota&focus=slot-a',
        actions: [{ id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' }],
        detail: { window: '5h', remaining_pct: 12 },
      }],
      staged: [{
        id: 'staged:diff:c-1', revision: 'r1:5555000000000005', change_ref: 'pr/99', change_key: 'pr-99',
        publish_state: 'local_draft', is_reply: true, summary: 'Draft reply on pr/99', author: 'human:owner',
        updated_at_ms: now - 200_000, route: '/?view=diff&change=pr%2F99',
        actions: [{ id: 'open', label: 'Review', door: 'read', method: 'GET', path: '/?view=diff&change=pr%2F99', primary: true }],
      }],
    },
    in_motion: {
      counts: { active: 10, running: 8, in_review: 2, queued: 1, approved: 0, blocked: 0, agents_working: 3, agents_online: 5 },
      goals: [{ id: 'g-2', title: 'Release hardening', status: 'in_progress', priority: 1, done: 3, active: 2, total: 5, route: '/?view=tasks&task=g-2' }],
      health: { status: 'healthy', total: 6, passing: 6, warning: 0, failing: 0, pending: 0 },
      quota: { bucket_key: 'slot-a', label: 'Slot A', used_pct: 88, remaining_pct: 12, window: '5h', health: 'warn', tight_count: 1 },
      links: [
        { view: 'tasks', label: 'Tasks', href: '/?view=tasks' },
        { view: 'flywheel', label: 'Flywheel', href: '/?view=flywheel' },
        { view: 'diff', label: 'Diff', href: '/?view=diff' },
        { view: 'agents', label: 'Agents', href: '/?view=agents' },
        { view: 'quota', label: 'Quota', href: '/?view=quota' },
        { view: 'views', label: 'Views', href: '/?view=views' },
      ],
    },
    ...overrides,
  };
}

async function killProc(proc: ChildProcess | null): Promise<void> {
  if (!proc) return;
  if (proc.exitCode === null && proc.signalCode === null) {
    proc.kill('SIGTERM');
    await Promise.race([
      new Promise<void>((r) => proc.once('exit', () => r())),
      sleep(2000).then(() => { if (proc.exitCode === null && proc.signalCode === null) proc.kill('SIGKILL'); }),
    ]);
    if (proc.exitCode === null && proc.signalCode === null) {
      await Promise.race([new Promise<void>((r) => proc.once('exit', () => r())), sleep(1000)]);
    }
  }
  proc.stdout?.destroy();
  proc.stderr?.destroy();
}

async function rmQuiet(dir: string): Promise<void> {
  if (!dir) return;
  try { await rm(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 }); } catch { /* best-effort */ }
}

async function startServer(extraToml = ''): Promise<{ baseUrl: string; tmp: string; proc: ChildProcess; stop: () => Promise<void> }> {
  assert.ok(IMP_BIN, 'IMP_BIN required');
  const port = await allocPort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-br-s-'));
  for (const sub of ['data', 'home', 'xdg', 'state', 'ui']) mkdirSync(join(tmp, sub), { recursive: true });
  const cfg = join(tmp, 'xdg', 'config.toml');
  writeFileSync(cfg, `[ui]\ndeveloper_mode = true\nuser_name = "owner"\ntheme = "terminal-one-dark"\ncolor_scheme = "dark"\n${extraToml}\n`, { mode: 0o600 });
  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_') || k.startsWith('IMP_PLUGIN')) delete env[k];
  Object.assign(env, {
    HOME: join(tmp, 'home'), XDG_CONFIG_HOME: join(tmp, 'xdg'), XDG_STATE_HOME: join(tmp, 'state'),
    IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1',
  });
  let log = '';
  const proc = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
    cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
  });
  proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  let ready = false;
  for (let i = 0; i < 120 && !ready; i++) {
    if (proc.exitCode !== null) throw new Error(`server exited ${proc.exitCode}: ${log}`);
    try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
    if (!ready) await sleep(100);
  }
  assert.equal(ready, true, `server did not become ready: ${log}`);
  return {
    baseUrl, tmp, proc,
    stop: async () => {
      await killProc(proc);
      await rmQuiet(tmp);
    },
  };
}

/**
 * Proxies a real `imp serve ui` `StaticUiHost` (real assets, plugins, CSS, SW,
 * and `/api/mvp/plugins`) with `imp-static-shell` stripped so CDP `Fetch.enable`
 * fixture tests (2, 4, 5, 6, 7, S3) continue exercising `brief.ts`'s full
 * `BriefSnapshot` wire contract (`answered` strip + 15m SLA, `card`, `one_way`
 * `confirm`, `resolves: false` blocked actions, and `/api/flywheel/triage/*` /
 * `/api/tasks/*` actions) that `swarm_aux.ts`'s `buildBriefPayload` does not
 * synthesize. Tests 1, 3, 9, task-7493, and task-7502 run directly against
 * `StaticUiHost` + Direct-Store `/stores/default/api/v1/*`.
 */
async function startBriefFixtureProxy(upstreamBase: string): Promise<{ url: string; stop: () => Promise<void> }> {
  const sseClients = new Set<ServerResponse>();
  const emptyRead = (q: unknown): Record<string, unknown> => {
    if (!q || typeof q !== 'object') return { Nodes: [] };
    const r = q as Record<string, unknown>;
    if ('Snapshot' in r) {
      const reads = Array.isArray((r['Snapshot'] as { reads?: unknown[] } | null)?.reads)
        ? (r['Snapshot'] as { reads: unknown[] }).reads
        : [];
      return { Snapshot: { seq: 1, results: reads.map(emptyRead) } };
    }
    if ('Node' in r) return { Node: null };
    if ('Edges' in r) return { Edges: [] };
    if ('TableQuery' in r) return { TableRows: [] };
    if ('TableGet' in r) return { TableRow: null };
    return { Nodes: [] };
  };
  const server: HttpServer = createHttpServer((req, res) => {
    void (async () => {
      const method = (req.method ?? 'GET').toUpperCase();
      const u = new URL(req.url ?? '/', upstreamBase);
      const sendJson = (status: number, body: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };
      if (u.pathname === '/config.json') { sendJson(200, { stores: [] }); return; }
      if (u.pathname === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
        res.write('event: hello\ndata: {"store_id":"default","store_uid":"brief-fix-uid","schema_version":1,"head_seq":1,"events_floor_seq":0}\n\n');
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (u.pathname === '/api/read' && method === 'POST') {
        const chunks: Buffer[] = [];
        for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
        let parsed: unknown = null;
        try { parsed = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}'); } catch { /* ignore */ }
        sendJson(200, emptyRead(parsed));
        return;
      }
      if (u.pathname === '/api/settings') {
        sendJson(200, {
          file: { path: 'config.toml', exists: true, writable: true, baseHash: 'brief-fix', overrideCount: 0 },
          pendingRestartKeys: [], allowRestart: false, sections: [], unmodeledSections: [],
        });
        return;
      }
      if (u.pathname === '/api/hello') {
        sendJson(200, { ok: true, store_id: 'default', store_uid: 'brief-fix-uid', schema_version: 1, capabilities: [] });
        return;
      }
      if (u.pathname === '/api/boot' || u.pathname === '/api/state' || u.pathname === '/api/stores') {
        sendJson(200, { ok: true, nodes: [], edges: [], stores: [], mounted_stores: [], head_seq: 1 });
        return;
      }
      if (u.pathname === '/api/channels') { sendJson(200, { ok: true, channels: [] }); return; }
      if (u.pathname === '/api/waiting' || u.pathname === '/api/inbox') { sendJson(200, { ok: true, items: [] }); return; }
      if (u.pathname === '/api/agents') { sendJson(200, { ok: true, agents: [], agent_types: [] }); return; }
      if (u.pathname === '/api/feed') { sendJson(200, { ok: true, items: [], replies: [], has_more: false }); return; }
      if (u.pathname === '/api/commit' && method === 'POST') { sendJson(200, { ok: true, head_seq: 1 }); return; }
      const isShellDoc = u.pathname === '/' || u.pathname === '/shell.html' || u.pathname === '/index.html';
      const fwdHeaders: Record<string, string> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        if (k === 'host' || k === 'connection' || k === 'accept-encoding') continue;
        if (isShellDoc && (k === 'if-none-match' || k === 'if-modified-since')) continue;
        if (typeof v === 'string') fwdHeaders[k] = v;
      }
      const up = await fetch(`${upstreamBase}${u.pathname}${u.search}`, { method, headers: fwdHeaders });
      let buf = Buffer.from(await up.arrayBuffer());
      const outHeaders: Record<string, string> = {};
      up.headers.forEach((v, k) => {
        if (k === 'content-encoding' || k === 'transfer-encoding' || k === 'content-length' || k === 'connection') return;
        outHeaders[k] = v;
      });
      if (isShellDoc && up.status === 200 && (outHeaders['content-type'] ?? '').includes('text/html')) {
        const html = buf.toString('utf8')
          .replace(/<meta\s+name="imp-static-shell"[^>]*>\s*/i, '<meta name="imp-instance-id" content="brief-fixture">\n  <meta name="imp-user-name" content="owner">\n  ');
        buf = Buffer.from(html, 'utf8');
        delete outHeaders['etag'];
        outHeaders['cache-control'] = 'no-store';
      }
      outHeaders['content-length'] = String(buf.byteLength);
      res.writeHead(up.status, outHeaders);
      res.end(buf);
    })().catch((err: unknown) => {
      if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' });
      res.end(String(err));
    });
  });
  await new Promise<void>((res, rej) => {
    server.once('error', rej);
    server.listen(0, '127.0.0.1', () => res());
  });
  const addr = server.address();
  assert.ok(addr && typeof addr === 'object');
  return {
    url: `http://127.0.0.1:${addr.port}`,
    stop: async () => {
      for (const r of sseClients) { try { r.end(); } catch { /* ignore */ } }
      sseClients.clear();
      server.closeAllConnections?.();
      await new Promise<void>((res) => server.close(() => res()));
    },
  };
}

describe('Chief of Staff Brief real-server CDP (task-417)', { skip: SKIP }, () => {
  let srv!: Awaited<ReturnType<typeof startServer>>;
  let fixProxy!: Awaited<ReturnType<typeof startBriefFixtureProxy>>;
  let chr: ChildProcess | null = null;
  let chrTmp = '';
  let cdp!: Cdp;
  let browserCdp: Cdp | null = null;
  let fetchCdp!: Cdp;
  let allowHttpErr = false;
  const errors: string[] = [];
  const requested: string[] = [];
  let intercept: ((rid: string, req: { url: string; method: string; postData?: string }) => boolean) | null = null;

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const dl = Date.now() + ms;
    while (Date.now() < dl) {
      if (await ev<boolean>(`return Boolean(${expr});`).catch(() => false)) return;
      await sleep(30);
    }
    throw new Error(`timeout waiting for: ${label}`);
  };
  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, maxTouchPoints: mobile ? 5 : 1 });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };
  const ptOf = async (sel: string): Promise<{ x: number; y: number }> => ev(`
    const el = document.querySelector(${JSON.stringify(sel)});
    if (!el) throw new Error('missing ' + ${JSON.stringify(sel)});
    el.scrollIntoView({ block: 'nearest' });
    let prev = null, r = el.getBoundingClientRect();
    for (let i = 0; i < 20; i++) {
      await new Promise((res) => requestAnimationFrame(res));
      r = el.getBoundingClientRect();
      if (prev && r.width > 0 && r.height > 0 && Math.abs(r.left - prev.left) < 0.5 && Math.abs(r.top - prev.top) < 0.5) break;
      prev = r;
    }
    if (r.width <= 0 || r.height <= 0) throw new Error('zero rect ' + ${JSON.stringify(sel)});
    return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
  `);
  const clickSel = async (sel: string): Promise<void> => {
    const { x, y } = await ptOf(sel);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1, buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };
  const pressKey = async (key: string, code: string, vk: number, modifiers = 0, text?: string): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, modifiers, ...(text ? { text } : {}) });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers });
  };
  const fulfill = (rid: string, status: number, body: unknown, extraHeaders: Array<{ name: string; value: string }> = []): void => {
    void fetchCdp.send('Fetch.fulfillRequest', {
      requestId: rid, responseCode: status,
      responseHeaders: [{ name: 'content-type', value: 'application/json' }, ...extraHeaders],
      body: Buffer.from(JSON.stringify(body)).toString('base64'),
    }).catch(() => {});
  };
  const readBadge = (): Promise<{ hidden: boolean; text: string }> => ev(`
    const b = document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]');
    return { hidden: !b || b.hidden, text: b && !b.hidden ? (b.textContent || '').trim() : '' };
  `);

  before(async () => {
    assert.ok(CHROME && IMP_BIN, 'Chrome and IMP_BIN required');
    srv = await startServer('[plugins.views]\nenabled = true');
    fixProxy = await startBriefFixtureProxy(srv.baseUrl);
    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-br-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(50);
    }
    assert.ok(wsUrl, 'missing CDP WS URL');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });
    const ver = (await (await fetch(`http://127.0.0.1:${cPort}/json/version`)).json()) as { webSocketDebuggerUrl?: string };
    browserCdp = ver.webSocketDebuggerUrl ? await openCdp(ver.webSocketDebuggerUrl) : null;
    fetchCdp = browserCdp ?? cdp;
    await fetchCdp.send('Fetch.enable', {
      patterns: [
        { urlPattern: '*/api/brief*' },
        { urlPattern: '*/api/inbox/*' },
        { urlPattern: '*/api/tasks/*' },
        { urlPattern: '*/api/reply*' },
        { urlPattern: '*/api/flywheel/triage/*' },
        { urlPattern: '*/api/flywheel/control*' },
        { urlPattern: '*/api/nodes/*' },
        { urlPattern: '*/api/feed*thread_root_id=th-*' },
        { urlPattern: '*/api/feed*thread_root_id=msg-*' },
        { urlPattern: '*/api/v1/query*' },
        { urlPattern: '*/api/v1/read*' },
        { urlPattern: '*/api/v1/commit*' },
      ],
    });
    fetchCdp.on('Fetch.requestPaused', (p) => {
      const rid = String(p['requestId']);
      const req = p['request'] as { url: string; method: string; postData?: string };
      requested.push(`${req.method} ${new URL(req.url).pathname}`);
      if (intercept && intercept(rid, req)) return;
      void fetchCdp.send('Fetch.continueRequest', { requestId: rid }).catch(() => {});
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { url?: string; method?: string } | undefined;
      if (req?.url?.startsWith('http')) requested.push(`${req.method ?? 'GET'} ${new URL(req.url).pathname}`);
    });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`pageerror: ${JSON.stringify(p['exceptionDetails'])}`));
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (!allowHttpErr && r && (r.status ?? 0) >= 400) errors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    browserCdp?.close();
    cdp?.close();
    await Promise.all([killProc(chr), fixProxy?.stop(), srv?.stop()]);
    await rmQuiet(chrTmp);
  });

  it('1. cold / stays on chat with 0 eager Brief loads, primary nav order, Decide-only SSE badge, and real omnibox reply (view:brief + resolves wait)', async () => {
    // Seed 1 completed task (Know only) via Direct-Store -> badge must stay hidden at 0.
    await dsSeedTask(srv.baseUrl, { title: 'Already shipped item', status: 'done', priority: 2 });
    requested.length = 0;
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/` });
    await waitFor(`window.__impWorkbench && !document.getElementById('shell')?.dataset.pluginsPending && window.__impWorkbench.state?.sync?.peek()?.phase === 'live'`, 'cold / ready');
    await sleep(150);

    const boot = await ev<{ view: string; slots: string[]; shortcut: string | null }>(`
      return {
        view: window.__impWorkbench.view.peek(),
        slots: [...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')].map((b) => b.dataset.slotId || ''),
        shortcut: document.querySelector('#imp-wb-nav button[data-slot-id="brief"]')?.getAttribute('aria-keyshortcuts') ?? null,
      };
    `);
    assert.equal(boot.view, 'chat', 'default / remains chat');
    assert.deepEqual(boot.slots, ['chat', 'brief', 'settings']);
    for (const omitted of ['tasks', 'agents', 'quota', 'flywheel', 'drafts', 'views']) {
      assert.equal(boot.slots.includes(omitted), false, `${omitted} omitted from default nav`);
    }
    const mvpPlugins = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as { enabled?: Array<{ name?: string }> };
    const hasViews = Boolean(mvpPlugins.enabled?.some((p) => p.name === 'views'));
    assert.equal(boot.shortcut, hasViews ? 'Control+2' : null);
    assert.deepEqual(await readBadge(), { hidden: true, text: '' }, 'Know-only never badges Brief');
    const eager = requested.filter((u) => u.includes('/brief.js') || u.includes('/brief_detail.js') || u.includes('/api/brief'));
    assert.deepEqual(eager, [], `0 eager Brief loads on cold /: ${eager.join(', ')}`);

    // Seed a real waiting question thread + canonical Chat task via Direct-Store -> 0 eager /api/brief GETs on cold /.
    const rep = await dsSeedReply(srv.baseUrl, {
      body: 'Should we ship release 1.2 tonight?',
      channel: 'main',
      author: 'agent:lead',
      tags: ['waiting:human:owner'],
    });
    const msgId = rep.id;
    assert.ok(msgId, `expected message id in ${JSON.stringify(rep)}`);
    const waitTask = await dsSeedTask(srv.baseUrl, {
      title: 'Should we ship release 1.2 tonight?',
      status: 'in_progress',
      priority: 1,
      channel: 'main',
      created_by: 'human:owner',
      origin_message_id: msgId,
      tags: ['waiting:human:owner'],
      extraBody: { thread_id: msgId },
    });
    assert.equal(requested.some((u) => u.includes('/api/brief')), false, 'cold / never triggers eager /api/brief GET');

    // Mod+2 opens Brief when views owns slot shortcuts (stays unbound when views is omitted);
    // select real Decide item, reply via docked omnibox -> resolves wait, tags view:brief, unwinds item.
    await pressKey('2', 'Digit2', 50, 2);
    if (!hasViews) {
      await sleep(50);
      assert.equal(await ev<string>(`return window.__impWorkbench.view.peek();`), 'chat', 'Mod+2 stays unbound when views is omitted');
      await clickSel('#imp-wb-nav button[data-slot-id="brief"]');
    }
    await waitFor(`window.__impWorkbench.view.peek() === 'brief' && document.querySelector('[data-widget="swarm.brief"] [data-part="waiting-list"] .sb-row')`, 'brief Waiting on me row');
    await waitFor(`document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]')?.textContent?.trim() === '1' && !document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]')?.hidden`, 'live Decide badge -> 1');
    await waitFor(`Boolean(document.querySelector('link[data-imp-ui-extra-bundle]')) && getComputedStyle(document.querySelector('[data-widget="swarm.brief"] .imp-decision-card-main')).cursor === 'pointer'`, 'components-extra.css attached on SPA nav to Brief');
    await clickSel('[data-widget="swarm.brief"] [data-part="waiting-list"] .sb-row .imp-decision-card-main');
    await waitFor(`new URLSearchParams(location.search).get('item')?.startsWith('decision:') && document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-body"]')?.hidden === false`, 'detail opened');
    await waitFor(`(document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-thread"]')?.textContent || '').includes('release 1.2')`, 'thread context loaded');
    await clickSel('#pane-bottombar imp-omnibox [data-part="input"], #pane-bottombar [data-part="omnibox-input"], #pane-bottombar textarea, #pane-bottombar input');
    await waitFor(`document.querySelector('[data-target-kind="task"]')?.getAttribute('data-target-task')?.startsWith('decision:') && Boolean(document.querySelector('#pane-bottombar imp-omnibox [data-part="input"]'))`, 'omnibox bound to Decide item');
    await ev(`document.querySelector('#pane-bottombar imp-omnibox [data-part="input"]')?.focus();`);
    await cdp.send('Input.insertText', { text: 'Yes, ship it tonight.' });
    await pressKey('Enter', 'Enter', 13, 0, '\r');
    await waitFor(`!new URLSearchParams(location.search).get('item') && document.querySelectorAll('[data-widget="swarm.brief"] [data-part="waiting-list"] .sb-row').length === 0`, 'reply resolved & unwound Needs you');
    await waitFor(`Boolean(document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]')?.hidden)`, 'badge hidden at 0');
    let sent: { tags?: string[]; body?: { body?: string; thread_id?: string } } | undefined;
    let lastReplies: unknown = [];
    for (let i = 0; i < 50 && !sent; i++) {
      const feed = await dsRead<{ Nodes?: Array<{ tags?: string[]; body?: { body?: string; thread_id?: string } }> }>(
        srv.baseUrl,
        { Nodes: { tags: ['message'], any_tags: [], exclude_tags: [] } },
      );
      lastReplies = feed.Nodes ?? [];
      sent = (feed.Nodes ?? []).find((r) => r.body?.body === 'Yes, ship it tonight.' && r.body?.thread_id === msgId);
      if (!sent) await sleep(100);
    }
    assert.ok(sent, `expected reply in thread: ${JSON.stringify(lastReplies)}`);
    let afterTags: string[] = ['waiting:human:owner'];
    for (let i = 0; i < 50; i++) {
      const afterTask = await dsReadNode(srv.baseUrl, waitTask.id);
      afterTags = Array.isArray(afterTask?.['tags']) ? (afterTask['tags'] as string[]) : [];
      if (!afterTags.some((t) => t.startsWith('waiting:'))) break;
      await sleep(100);
    }
    assert.equal(afterTags.some((t) => t.startsWith('waiting:')), false, `reply resolved server-side wait, got ${JSON.stringify(afterTags)}`);
    assert.ok(sent.tags?.includes('view:brief'), `expected view:brief tag, got ${JSON.stringify(sent.tags)}`);
    await waitFor(`document.querySelector('[data-widget="swarm.brief"] [data-part="active-section"]')?.title === 'Active (1)' && document.querySelectorAll('[data-widget="swarm.brief"] [data-part="waiting-list"] .sb-row').length === 0`, 'resolved task stays out of Needs you after refresh');
    assert.deepEqual(errors, []);
  });

  it('2. density/RTL/CLS across 375/443/1024/1440, two-section ordering, 0 ms actions + Undo + confirm gate + rollback + Snooze menu roundtrip, j/k, drafts, search, truncation, stale links, SWR & 401 wipe', async () => {
    const now = Date.now();
    let fixture = makeRichFixture(now);
    let pausedPost: { rid: string; url: string; body: Record<string, unknown> } | null = null;
    let pauseNextPost = false;
    let nextPostStatus: { code: number; body: unknown } | null = null;
    let nextReplyStatus: { code: number; body: unknown } | null = null;
    let priorDecide: unknown[] | null = null;
    const ROW_SEL = '[data-widget="swarm.brief"] :is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row';

    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        fulfill(rid, 200, fixture, [{ name: 'etag', value: `W/"f-${fixture['state_version']}"` }]);
        return true;
      }
      if (req.method === 'GET' && u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'th-10') {
        fulfill(rid, 200, { ok: true, root: { id: 'th-10', owner: 'agent:lead', body: { body: 'Pick >ch or #ch?', created_at: now - 600_000 } }, replies: [] });
        return true;
      }
      if (req.method === 'POST' && u.pathname === '/api/reply' && nextReplyStatus) {
        const s = nextReplyStatus; nextReplyStatus = null;
        fulfill(rid, s.code, s.body);
        return true;
      }
      if ((req.method === 'POST' || req.method === 'PATCH') && (u.pathname === '/api/brief/actions' || u.pathname.startsWith('/api/inbox/') || u.pathname.startsWith('/api/tasks/') || u.pathname.startsWith('/api/flywheel/triage/'))) {
        const body = req.postData ? JSON.parse(req.postData) as Record<string, unknown> : {};
        if (pauseNextPost) { pauseNextPost = false; pausedPost = { rid, url: u.pathname, body }; return true; }
        if (nextPostStatus) { const s = nextPostStatus; nextPostStatus = null; fulfill(rid, s.code, s.body); return true; }
        const act = String(body['action'] ?? '');
        if (act === 'undismiss' || act === 'unsnooze') {
          if (priorDecide) fixture = { ...fixture, decide: priorDecide, decide_count: priorDecide.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (act === 'dismiss' || act === 'snooze') {
          const cur = fixture['decide'] as Array<{ id: string }>;
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== body['item_id']);
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (u.pathname.startsWith('/api/inbox/')) {
          const cur = fixture['decide'] as Array<{ id: string }>;
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== 'approval:inbox:inb-1');
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        }
        fulfill(rid, 200, { ok: true, state_version: fixture['state_version'] });
        return true;
      }
      return false;
    };

    try {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3`, '3 rich brief rows');
      await waitFor(`document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]')?.textContent?.trim() === '3'`, 'nav badge -> 3');
      assert.deepEqual(await readBadge(), { hidden: false, text: '3' });

      // Strictly two sections: Waiting on me (2) above Needs attention (1); zero legacy status-bar/Know/In-motion DOM.
      const layout = await ev<{
        secTitles: string[];
        renderedIds: string[];
        legacyCount: number;
      }>(`
        const root = document.querySelector('[data-widget="swarm.brief"]');
        const secs = [...root.querySelectorAll('imp-section')].filter((s) => !s.hidden);
        const rows = [...root.querySelectorAll(':is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row')];
        const legacy = root.querySelectorAll('[data-part="status-bar"], [data-action="mark-caught-up"], [data-part="know-section"], [data-part="narrative"], [data-part="shipped-section"], [data-part="heads-up-list"], [data-part="staged-list"], [data-part="in-motion-section"]');
        return {
          secTitles: secs.map((s) => s.title),
          renderedIds: rows.map((r) => r.dataset.itemId || ''),
          legacyCount: legacy.length,
        };
      `);
      assert.deepEqual(layout.secTitles, ['Needs you (3)']);
      assert.deepEqual(layout.renderedIds, ['approval:inbox:inb-1', 'decision:task:t-10', 'triage:binding:b-9'], 'p=2 decision renders above p=1 triage');
      assert.equal(layout.legacyCount, 0, 'zero legacy status-bar/Know/In-motion elements in Brief DOM');

      // Viewport & LTR/RTL density + hit-box + overflow audit (100% & 125% text scale).
      for (const [w, h, mob] of [[375, 812, true], [443, 862, true], [1024, 768, false], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const scale of mob ? [1, 1.25] : [1]) {
            await ev(`document.documentElement.dir = ${JSON.stringify(dir)}; document.documentElement.style.setProperty('--imp-text-scale', ${JSON.stringify(String(scale))}); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
            await waitFor(`(document.querySelector('section.swarm-br :is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row')?.getBoundingClientRect().width ?? 0) > 0`, `${w}x${h} ${dir} ${scale} rows visible`);
            const m = await ev<{
              ovX: number; scrOvX: number; maxRowH: number; badgeHs: number[];
              minHitW: number; minHitH: number; overlaps: number; ratio: number; nestedCards: number;
              multiRowBtns: number; iconOnlyBtns: number;
            }>(`
              const root = document.querySelector('section.swarm-br');
              const scr = root.querySelector('[data-part="scroll"]');
              const rows = [...root.querySelectorAll(':is([data-part="waiting-list"], [data-part="attention-list"]) .sb-row')];
              const allRows = [...root.querySelectorAll('.sb-row')].filter((r) => r.getBoundingClientRect().height > 0);
              const badges = [...root.querySelectorAll('imp-badge')].filter((b) => b.getBoundingClientRect().width > 0);
              let minHitW = Infinity, minHitH = Infinity, overlaps = 0, multiRowBtns = 0, iconOnlyBtns = 0;
              for (const row of rows) {
                const els = [...row.querySelectorAll('.imp-decision-card-main, imp-button')].filter((e) => !e.hidden && e.getBoundingClientRect().width > 0);
                const rs = els.map((e) => e.getBoundingClientRect());
                for (const r of rs) { minHitW = Math.min(minHitW, r.width); minHitH = Math.min(minHitH, r.height); }
                for (let i = 0; i < rs.length; i++) for (let j = i + 1; j < rs.length; j++) {
                  if (rs[i].left < rs[j].right - 0.5 && rs[j].left < rs[i].right - 0.5 && rs[i].top < rs[j].bottom - 0.5 && rs[j].top < rs[i].bottom - 0.5) overlaps++;
                }
                const btns = [...row.querySelectorAll('.imp-decision-card-actions imp-button')].filter((e) => !e.hidden && e.getBoundingClientRect().width > 0);
                for (const b of btns) if (b.hasAttribute('icon-only') || !(b.textContent || '').trim()) iconOnlyBtns++;
                if (btns.length > 1) {
                  const tops = btns.map((b) => b.getBoundingClientRect().top);
                  if (Math.max(...tops) - Math.min(...tops) > 3) multiRowBtns++;
                }
              }
              const sr = scr.getBoundingClientRect();
              const bot = document.getElementById('pane-bottombar')?.getBoundingClientRect();
              const visBottom = bot && bot.top < sr.bottom ? bot.top : sr.bottom;
              return {
                ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                scrOvX: scr.scrollWidth - scr.clientWidth,
                maxRowH: Math.max(...allRows.map((r) => r.getBoundingClientRect().height)),
                badgeHs: badges.map((b) => b.getBoundingClientRect().height),
                minHitW, minHitH, overlaps,
                ratio: Math.max(0, visBottom - sr.top) / window.innerHeight,
                nestedCards: root.querySelectorAll('imp-card').length,
                multiRowBtns, iconOnlyBtns,
              };
            `);
            const tag = `${w}x${h} ${dir} scale=${scale}`;
            assert.ok(m.ovX <= 0 && m.scrOvX <= 0, `${tag}: overflow doc=${m.ovX} scr=${m.scrOvX}`);
            assert.ok(m.maxRowH <= Math.ceil((mob ? 260 : 200) * scale), `${tag}: maxRowH=${m.maxRowH}`);
            for (const bh of m.badgeHs) assert.ok(bh >= 20 && bh <= Math.ceil(24 * scale), `${tag}: badgeH=${bh}`);
            assert.equal(m.overlaps, 0, `${tag}: overlapping hit boxes`);
            assert.equal(m.nestedCards, 0, `${tag}: zero nested cards`);
            assert.equal(m.multiRowBtns, 0, `${tag}: action buttons wrapped across rows`);
            assert.equal(m.iconOnlyBtns, 0, `${tag}: zero unlabeled icon-only buttons on cards`);
            if (mob) {
              assert.ok(m.minHitW >= 44 && m.minHitH >= 44, `${tag}: coarse hit ${m.minHitW}x${m.minHitH}`);
              if (scale === 1) assert.ok(m.ratio >= 0.65, `${tag}: content ratio ${m.ratio.toFixed(3)} < 0.65`);
            } else if (w === 1440 && scale === 1) {
              assert.ok(m.ratio >= 0.75, `${tag}: content ratio ${m.ratio.toFixed(3)} < 0.75`);
            }
          }
        }
      }
      await ev(`document.documentElement.removeAttribute('dir'); document.documentElement.style.removeProperty('--imp-text-scale');`);
      await setVp(1440, 900, false);

      // Snooze <imp-menu> symmetric open/close: inner <imp-icon> tap -> re-tap close -> 3rd open -> outside -> open -> Escape + focus restore.
      const snzBtn = '[data-item-id="triage:binding:b-9"] [data-action="snooze"]';
      const snzIcon = `${snzBtn} imp-icon`;
      await clickSel(snzIcon);
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu open 1');
      assert.equal(await ev<string | null>(`return document.querySelector(${JSON.stringify(snzBtn)})?.getAttribute('aria-expanded');`), 'true');
      await clickSel(snzIcon);
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu re-tap close');
      assert.equal(await ev<string | null>(`return document.querySelector(${JSON.stringify(snzBtn)})?.getAttribute('aria-expanded');`), 'false');
      await clickSel(snzBtn);
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu reopen 3');
      // Outside click on empty scroll space below sections closes menu without toggling any section.
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 500, y: 650 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 500, y: 650, button: 'left', clickCount: 1, buttons: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 500, y: 650, button: 'left', clickCount: 1 });
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu outside close');
      await clickSel(snzBtn);
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu open for Esc');
      // j/k must not fire while overlay is open.
      await pressKey('j', 'KeyJ', 74);
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), null, 'j blocked by open menu');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu Esc close');
      assert.equal(await ev<boolean>(`return document.activeElement === document.querySelector(${JSON.stringify(snzBtn)}) && !document.body.inert && !document.documentElement.hasAttribute('data-scroll-locked');`), true, 'focus restored & 0 stuck lock');

      // Cross-section j/k traversal (via shared KeyEngine [[ui.shortcuts]]), IME guard, separate per-item omnibox drafts, Escape unwind + focus restore.
      assert.deepEqual(
        await ev<string[][]>(`return [['swarm.brief.next'], ['swarm.brief.prev']].map(([c]) => [...window.__impWorkbench.keyEngine.chordsFor(c)]);`),
        [['j'], ['k']],
        'Brief j/k declared on shared KeyEngine',
      );
      await ev(`document.dispatchEvent(new KeyboardEvent('keydown', { key: 'j', isComposing: true, bubbles: true }));`);
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), null, 'j blocked during IME');
      await pressKey('j', 'KeyJ', 74);
      await waitFor(`new URLSearchParams(location.search).get('item') === 'approval:inbox:inb-1'`, 'j selects first Waiting on me row');
      await clickSel('#pane-bottombar imp-omnibox [data-part="input"], #pane-bottombar textarea, #pane-bottombar input');
      await waitFor(`document.querySelector('[data-target-kind="task"]')?.getAttribute('data-target-task') === 'approval:inbox:inb-1' && Boolean(document.querySelector('#pane-bottombar imp-omnibox [data-part="input"]'))`, 'omnibox hydrated');
      await ev(`document.querySelector('#pane-bottombar imp-omnibox [data-part="input"]')?.focus();`);
      await cdp.send('Input.insertText', { text: 'draft-one-jk' });
      await pressKey('j', 'KeyJ', 74, 0, 'j');
      await waitFor(`window.__impWorkbench.drafts.get('task:approval:inbox:inb-1')?.text === 'draft-one-jkj'`, 'draft-one-jkj persisted for inb-1');
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), 'approval:inbox:inb-1', 'j blocked in editable');
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-10'`, 'open t-10');
      await waitFor(`(document.querySelector('#pane-bottombar imp-omnibox')?.value ?? '') === ''`, 'separate draft for t-10');
      await clickSel('[data-item-id="approval:inbox:inb-1"] .imp-decision-card-main');
      await waitFor(`(document.querySelector('#pane-bottombar imp-omnibox')?.value ?? '').startsWith('draft-one-jk')`, 'draft-one preserved');
      await pressKey('j', 'KeyJ', 74);
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-10'`, 'j advances Waiting row 1 -> Waiting row 2');
      await pressKey('j', 'KeyJ', 74);
      await waitFor(`new URLSearchParams(location.search).get('item') === 'triage:binding:b-9'`, 'j crosses Waiting on me -> Needs attention');
      await pressKey('k', 'KeyK', 75);
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-10'`, 'k crosses Needs attention -> Waiting on me');
      await pressKey('k', 'KeyK', 75);
      await waitFor(`new URLSearchParams(location.search).get('item') === 'approval:inbox:inb-1'`, 'k steps back to row 1');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'Escape unwinds detail');
      await waitFor(`document.activeElement === document.querySelector('[data-item-id="approval:inbox:inb-1"] .imp-decision-card-main')`, 'focus restored to row');
      assert.equal(await ev<string | null>(`return document.querySelector('[data-target-kind="omni"]')?.getAttribute('data-target-channel') ?? null;`), 'main', 'bare Brief targets main');

      // Failed resolving reply after optimistic cross-section auto-advance must restore draft origin.params.item to ORIGINAL item (t-10), not b-9.
      allowHttpErr = true;
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-10'`, 'open t-10 for failed reply');
      await clickSel('#pane-bottombar imp-omnibox [data-part="input"]');
      await ev(`document.querySelector('#pane-bottombar imp-omnibox [data-part="input"]')?.focus();`);
      await cdp.send('Input.insertText', { text: 'reply-origin-regression' });
      nextReplyStatus = { code: 500, body: { error: 'reply-boom' } };
      await pressKey('Enter', 'Enter', 13, 0, '\r');
      for (let i = 0; i < 100 && nextReplyStatus !== null; i++) await sleep(20);
      assert.equal(nextReplyStatus, null, 'failed reply POST intercepted');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'triage:binding:b-9' && window.__impWorkbench.drafts.get('task:decision:task:t-10')?.text === 'reply-origin-regression'`, 'failed reply restored to task:decision:task:t-10 after cross-section auto-advance');
      const restoredOrigin = await ev<{ view?: string; item?: string }>(`
        const d = window.__impWorkbench.drafts.get('task:decision:task:t-10');
        return { view: d?.origin?.view, item: d?.origin?.params?.item };
      `);
      assert.deepEqual(restoredOrigin, { view: 'brief', item: 'decision:task:t-10' }, 'restored draft pins original item, not auto-advanced next item');
      await ev(`window.__impWorkbench.drafts.clear('task:decision:task:t-10');`);
      allowHttpErr = false;

      // Snooze only Needs attention item -> hides empty Needs attention section while keeping Waiting on me visible and zero-state hidden; Undo restores.
      await clickSel(snzBtn);
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu open for select');
      await clickSel('[data-part="brief-snooze-menu"] [role="menuitem"]');
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'snooze menu closed on selection');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (2)' && document.querySelector('[data-part="waiting-section"]')?.hidden === false && document.querySelector('[data-part="zero-state"]')?.hidden === true`, 'triage snoozed & zero-state stays hidden');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed')))`, 'Snoozed Undo toast');
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed')).triggerUndo();`);
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (3)' && document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3 && Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.message || '').includes('Restored')))`, 'Snooze Undo restored triage row & settled');
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      const refreshBrief = async (): Promise<void> => {
        await ev(`
          const u = performance.getEntriesByType('resource').map((r) => r.name).find((n) => /\\/brief\\.js(?:\\?|$)/.test(n));
          if (!u) throw new Error('brief.js resource entry not found');
          const m = await import(u);
          await m.getBriefController(document)?.refresh({ invalidate: true });
        `);
      };
      // request_changes comment survives failed PATCH and same-item revision bump.
      fixture = {
        ...fixture,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((d) =>
          d['id'] === 'decision:task:t-10'
            ? {
                ...d,
                revision: 'r1b:2222000000000002',
                actions: [
                  ...(d['actions'] as unknown[]),
                  { id: 'request_changes', label: 'Request changes', door: 'two_way', method: 'PATCH', path: '/api/tasks/t-10', body: { verdict: 'changes' }, requires_input: true },
                ],
              }
            : d,
        ),
        state_version: Number(fixture['state_version']) + 1,
      };
      await ev(`window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: 'decision:task:t-10' });`);
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await refreshBrief();
      await waitFor(`Boolean(document.querySelector('[data-widget="swarm.brief_detail"] [data-action-id="request_changes"]'))`, 'request_changes button visible');
      await clickSel('[data-widget="swarm.brief_detail"] [data-action-id="request_changes"]');
      await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="changes-form"]')?.hidden === false`, 'changes form open');
      await ev(`const i = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="changes-form"] input'); i.focus(); i.value = 'keep-my-review-note'; i.dispatchEvent(new Event('input', { bubbles: true }));`);
      // Same-item revision bump must NOT wipe the open form or mid-typing text.
      fixture = {
        ...fixture,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((d) =>
          d['id'] === 'decision:task:t-10' ? { ...d, revision: 'r2:2222000000000099' } : d,
        ),
        state_version: Number(fixture['state_version']) + 1,
      };
      await refreshBrief();
      assert.equal(
        await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="changes-form"] input')?.value || '';`),
        'keep-my-review-note',
        'same-item revision bump preserves request_changes draft',
      );
      // Failed submit (500) must reopen the form with the comment intact.
      allowHttpErr = true;
      nextPostStatus = { code: 500, body: { error: 'changes-500' } };
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="submit-changes"]');
      await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="changes-form"]')?.hidden === false && document.querySelector('[data-widget="swarm.brief_detail"] [data-part="changes-form"] input')?.value === 'keep-my-review-note'`, 'failed request_changes restores comment & reopens form');
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="cancel-changes"]');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'Escape unwinds after request_changes');
      allowHttpErr = false;
      fixture = makeRichFixture(now);
      await refreshBrief();
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Enriched TaskTriageContext renders cleanly in an already-open triage pane at the SAME revision,
      // escapes HTML strictly via textContent, suppresses raw internal fields, and keeps 0px overflow (375/443/1440, LTR & RTL).
      fixture = {
        ...fixture,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((d) =>
          d['id'] === 'triage:binding:b-9'
            ? {
                ...d,
                detail: {
                  id: 'b-9',
                  title: '[shift-left:canary] raw title',
                  ask: 'Retry flaky upload fixture',
                  source: 'shift_left',
                  kind: 'shift_left_ratchet',
                  trusted: false,
                  priority: 2,
                  action_path: '/api/flywheel/triage/b-9',
                  expected_revision: 'rev-1',
                  updated_at: now - 300_000,
                },
              }
            : d,
        ),
        state_version: Number(fixture['state_version']) + 1,
      };
      await refreshBrief();
      await clickSel('[data-item-id="triage:binding:b-9"] .imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'triage:binding:b-9'`, 'open triage b-9');
      const rawTerms = await ev<string[]>(`return [...document.querySelectorAll('[data-widget="swarm.brief_detail"] .sb-dl dt')].map((e) => e.textContent || '');`);
      for (const bad of ['Id', 'Action path', 'Expected revision', 'Title', 'Ask', 'Context', 'Updated at']) {
        assert.equal(rawTerms.includes(bad), false, `unenriched triage pane must suppress ${bad}`);
      }
      // Enrich at the SAME revision while the detail pane stays open.
      fixture = {
        ...fixture,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((d) =>
          d['id'] === 'triage:binding:b-9'
            ? {
                ...d,
                title: '2 canary rollbacks: UI probe',
                summary: 'UI probe rolled back twice in 24h.',
                detail: {
                  ...(d['detail'] as Record<string, unknown>),
                  context: {
                    kind_label: 'Shift-left guard',
                    source_label: 'Canary',
                    severity: 'error',
                    headline: '2 canary rollbacks: UI probe',
                    summary: 'UI probe rolled back twice in 24h.',
                    why_it_matters: '<img src=x onerror=alert(1)> blocks promotion',
                    finding_count: 2,
                    findings: [
                      { summary: '<script>evil()</script> selector race', location: 'brief.ts:42', detail: 'Cold boot' },
                      { summary: 'Stale ETag retry', location: 'brief.ts:90' },
                    ],
                    recommendation: 'Add deterministic ready check.',
                    downsides: 'Adds 1.2s to verify.',
                    caveat: 'Cold reconnects untested.',
                    scope_label: 'packages/swarm/ui',
                    detail: 'Observed twice in canary window.',
                    accept_hint: 'Creates a P2 task.',
                    reject_hint: 'Dismisses until revision changes.',
                  },
                },
              }
            : d,
        ),
        state_version: Number(fixture['state_version']) + 1,
      };
      await refreshBrief();
      await waitFor(`(document.querySelector('[data-widget="swarm.brief_detail"] .sb-dl')?.textContent || '').includes('Adds 1.2s to verify.')`, 'open triage pane updated on same-revision enrichment');
      const triCheck = await ev<{ title: string; sum: string; dts: string[]; text: string; injected: number }>(`
        const det = document.querySelector('[data-widget="swarm.brief_detail"]');
        const dl = det.querySelector('.sb-dl');
        return {
          title: det.querySelector('.sb-ht')?.textContent || '',
          sum: det.querySelector('[data-part="detail-summary"]')?.textContent || '',
          dts: [...dl.querySelectorAll('dt')].map((e) => e.textContent || ''),
          text: dl.textContent || '',
          injected: dl.querySelectorAll('img, script').length,
        };
      `);
      assert.equal(triCheck.title, '2 canary rollbacks: UI probe');
      assert.equal(triCheck.sum, 'UI probe rolled back twice in 24h.');
      assert.equal(triCheck.injected, 0, 'untrusted triage context must never inject HTML');
      assert.equal(triCheck.dts.includes('Summary'), false, 'must not duplicate context.summary in dl');
      for (const want of ['Type', 'Why it matters', 'Findings (2)', 'Recommendation', 'Downsides', 'Caveat', 'Scope', 'Details', 'If accepted', 'If rejected']) {
        assert.equal(triCheck.dts.includes(want), true, `missing enriched term ${want}: ${triCheck.dts.join(', ')}`);
      }
      assert.ok(triCheck.text.includes('<img src=x onerror=alert(1)> blocks promotion'));
      assert.ok(triCheck.text.includes('<script>evil()</script> selector race (brief.ts:42)'));
      for (const [w, h, mob] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`document.documentElement.dir = ${JSON.stringify(dir)}; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
          const ov = await ev<{ docOv: number; scrOv: number }>(`
            const scr = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-scroll"]');
            return {
              docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              scrOv: scr ? scr.scrollWidth - scr.clientWidth : 0,
            };
          `);
          assert.ok(ov.docOv <= 0 && ov.scrOv <= 0, `triage detail ${w}x${h} ${dir} overflow: doc=${ov.docOv} scr=${ov.scrOv}`);
        }
      }
      await ev(`document.documentElement.removeAttribute('dir');`);
      await setVp(1440, 900, false);
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'Escape unwinds triage detail');
      fixture = makeRichFixture(now);
      await refreshBrief();

      // Mobile stack & Back unwind + 1024 drawer.
      await setVp(1024, 768, false);
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-body"]')?.hidden === false`, '1024 detail open');
      await setVp(375, 812, true);
      await clickSel('#imp-wb-btn-back');
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'mobile Back unwinds detail');
      await setVp(1440, 900, false);

      // One-way <imp-confirm-gate> cancel leaves row intact; confirm dispatches & removes row.
      await clickSel('[data-item-id="approval:inbox:inb-1"] [data-action="primary"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'confirm gate open');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('imp-confirm-gate[open]')`, 'confirm gate cancelled');
      assert.equal(await ev<number>(`return document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length;`), 3);
      await clickSel('[data-item-id="approval:inbox:inb-1"] [data-action="primary"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'confirm gate open 2');
      await clickSel('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor(`!document.querySelector('imp-confirm-gate[open]') && document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 2`, 'confirm gate accepted & removed row');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.message || '').includes('Allow done')))`, 'confirm gate POST settled');
      fixture = makeRichFixture(now);
      await refreshBrief();
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3`, 'fixture reset to 3 rows');

      // 0 ms canonical Snooze of last Waiting on me row (t-10) -> auto-advances across section to first Needs attention row (b-9) + Undo restores into Waiting on me (2).
      const snoozeFirst = async (itemId: string): Promise<void> => {
        await clickSel(`[data-item-id="${itemId}"] [data-action="snooze"]`);
        await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, `snooze menu open for ${itemId}`);
        await clickSel('[data-part="brief-snooze-menu"] [role="menuitem"]');
      };
      assert.equal(await ev<number>(`return document.querySelectorAll('[data-action="dismiss"]').length;`), 0, 'Hide from Brief only removed');
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-10'`, 't-10 open');
      await clickSel('[data-item-id="decision:task:t-10"] [data-action="snooze"]');
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 't-10 snooze menu open');
      assert.deepEqual(
        await ev<string[]>(`return [...document.querySelectorAll('[data-part="brief-snooze-menu"] [role="menuitem"]')].map((e) => (e.textContent || '').trim());`),
        ['1h', '4h', 'Tomorrow 9 AM', '1 week'],
      );
      pauseNextPost = true;
      await clickSel('[data-part="brief-snooze-menu"] [role="menuitem"]');
      for (let i = 0; i < 60 && !pausedPost; i++) await sleep(20);
      assert.ok(pausedPost, 'snooze POST paused');
      assert.equal(await ev<number>(`return document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length;`), 2, '0 ms row removal');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="waiting-section"]')?.title || '';`), 'Needs you (2)');
      assert.deepEqual(await readBadge(), { hidden: false, text: '2' }, '0 ms badge update');
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), 'triage:binding:b-9', 'auto-advanced across sections to first Needs attention row');
      priorDecide = fixture['decide'] as unknown[];
      fixture = { ...fixture, decide: (priorDecide as Array<{ id: string }>).filter((d) => d.id !== 'decision:task:t-10'), decide_count: 2 };
      fulfill(pausedPost.rid, 200, { ok: true, snoozed_until_ms: Date.now() + 3_600_000 });
      pausedPost = null;
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed (1h)')))`, 'Snoozed Undo toast');
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed (1h)')).triggerUndo();`);
      await waitFor(`document.querySelectorAll('[data-part="waiting-list"] .sb-row').length === 3 && document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (3)' && Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.message || '').includes('Restored')))`, 'Undo restored t-10 to Needs you & settled');

      // 500 & 409 & 403 rollback restores row into original section and updates counts & badge.
      allowHttpErr = true;
      for (const code of [500, 409, 403]) {
        nextPostStatus = { code, body: { error: `err-${code}` } };
        await snoozeFirst('triage:binding:b-9');
        await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && ((t.textContent || '') + ' ' + (t.description || '') + ' ' + (t.message || '')).includes('err-${code}')))`, `toast for ${code}`);
        assert.equal(await ev<number>(`return document.querySelectorAll('[data-part="waiting-list"] .sb-row').length;`), 3, `${code} rolled back into Needs you`);
        assert.deepEqual(await readBadge(), { hidden: false, text: '3' });
      }
      allowHttpErr = false;

      // #waiting, #attention, #triage, empty-filtered + Clear filter, and Escape clear.
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: '', q: '#waiting' });`);
      await waitFor(`document.querySelectorAll('[data-part="waiting-list"] .sb-row').length === 2 && Boolean(document.querySelector('[data-filter-tag="waiting"]'))`, '#waiting filtered');
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: '', q: '#attention' });`);
      await waitFor(`document.querySelectorAll('[data-part="waiting-list"] .sb-row').length === 1 && Boolean(document.querySelector('[data-filter-tag="attention"]'))`, '#attention filtered');
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: '', q: '#triage nonexistent-xyz' });`);
      await waitFor(`document.querySelector('section.swarm-br')?.dataset.loadState === 'empty-filtered' && document.querySelector('section.swarm-br [data-part="state-card"]')?.hidden === false`, 'empty-filtered rendered');
      await clickSel('section.swarm-br [data-action="clear-filter-empty"]');
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3 && !new URLSearchParams(location.search).get('q')`, 'Clear filter restored all rows');
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: '', q: '#triage' });`);
      await waitFor(`document.querySelectorAll('[data-part="waiting-list"] .sb-row').length === 1 && Boolean(document.querySelector('[data-filter-tag="triage"]'))`, '#triage filtered');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3 && !new URLSearchParams(location.search).get('q')`, 'Escape cleared filter');

      // Truncated state (decide_truncated: true, decide_count > decide.length) keeps nav badge at decide_count (capped 99+) and shows honest note.
      fixture = { ...makeRichFixture(now), decide_count: 105, decide_truncated: true, state_version: 20 };
      await refreshBrief();
      await waitFor(`document.querySelector('[data-part="truncation-note"]')?.hidden === false && (document.querySelector('[data-part="truncation-note"]')?.textContent || '').includes('Showing 3 of 105')`, 'truncation note shown');
      assert.deepEqual(await readBadge(), { hidden: false, text: '99+' }, 'badge reflects full decide_count when truncated');

      // Trimmed response (omitting watermark/know/in_motion) + disabled target plugin omits Open in <View>.
      const trimmedFixture: Record<string, unknown> = {
        ...makeRichFixture(now),
        plugins: { swarm: true, tasks: false, flywheel: true, models: true, diff: true, views: true },
        state_version: 21,
      };
      delete trimmedFixture['watermark'];
      delete trimmedFixture['know'];
      delete trimmedFixture['in_motion'];
      fixture = trimmedFixture;
      await refreshBrief();
      await waitFor(`document.querySelector('[data-part="truncation-note"]')?.hidden === true && document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3`, 'trimmed payload renders cleanly');
      await clickSel('[data-item-id="decision:task:t-10"] .imp-decision-card-main');
      await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-body"]')?.hidden === false`, 'detail open for tasks item');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-widget="swarm.brief_detail"] [data-action="open-in-view"]')?.hidden);`), true, 'Open in Tasks omitted when tasks plugin disabled');
      await clickSel('[data-item-id="triage:binding:b-9"] .imp-decision-card-main');
      await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-action="open-in-view"]')?.hidden === false && (document.querySelector('[data-widget="swarm.brief_detail"] [data-action="open-in-view"]')?.textContent || '').includes('Open in Flywheel')`, 'Open in Flywheel shown when flywheel enabled');

      // Stale ?item=shipped:/heads_up:/staged: deep-links render clean unavailable state without crashing and unwind on Escape.
      for (const staleId of ['shipped:goal:g-1', 'heads_up:quota:slot-a', 'staged:diff:c-1']) {
        await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'brief', item: ${JSON.stringify(staleId)} });`);
        await waitFor(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-empty"]')?.hidden === false && (document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-empty"]')?.title || '') === 'Item no longer in Brief'`, `stale ${staleId} shows clean missing state`);
        await pressKey('Escape', 'Escape', 27);
        await waitFor(`!new URLSearchParams(location.search).get('item')`, `Escape unwinds stale ${staleId}`);
      }

      // Reset to full fixture for warm reload SWR + CLS <= 0.01 + 401 wipe.
      fixture = makeRichFixture(now, { state_version: 22 });
      await refreshBrief();
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3`, 'fixture ready for reload');
      assert.equal(await ev<boolean>(`return Boolean(window.__impWorkbench.offlineCache?.peekPage?.('snap:swarm_brief', { allowStale: true }));`), true, 'snap:swarm_brief persisted');
      await cdp.send('Page.reload');
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 3`, 'warm reload ready');
      await sleep(150);
      const cls = await ev<number>(`return Number(window.__impDensityCls?.total ?? 0);`);
      assert.ok(cls <= 0.01, `warm reload CLS ${cls} > 0.01`);

      // 401 wipes cached Brief snapshot, DOM rows, and nav badge immediately.
      allowHttpErr = true;
      nextPostStatus = { code: 401, body: { error: 'session expired' } };
      await snoozeFirst('triage:binding:b-9');
      await waitFor(`document.querySelectorAll(${JSON.stringify(ROW_SEL)}).length === 0 && window.__impWorkbench.offlineCache?.peekPage?.('snap:swarm_brief', { allowStale: true }) === null`, '401 wiped DOM & cache');
      assert.deepEqual(await readBadge(), { hidden: true, text: '' }, '401 wiped nav badge');
      await sleep(100);
      allowHttpErr = false;
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      allowHttpErr = false;
    }
  });

  it('3. disabled plugins (tasks, flywheel, models, diff, views) render clean zero state with zero legacy chrome and hidden badge', async () => {
    const slim = await startServer([
      '[plugins.tasks]\nenabled = false',
      '[plugins.flywheel]\nenabled = false',
      '[plugins.models]\nenabled = false',
      '[plugins.quota_guard]\nenabled = false',
      '[plugins.diff]\nenabled = false',
      '[plugins.views]\nenabled = false',
    ].join('\n'));
    try {
      errors.length = 0;
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${slim.baseUrl}/?view=brief` });
      await waitFor(`document.querySelector('[data-widget="swarm.brief"] [data-part="zero-state"]')?.hidden === false`, 'slim zero state');
      const info = await ev<{ zero: string; visibleSections: number; legacyCount: number; badgeHidden: boolean }>(`
        const root = document.querySelector('[data-widget="swarm.brief"]');
        const b = document.querySelector('#imp-wb-nav button[data-slot-id="brief"] imp-badge[data-part="count"]');
        return {
          zero: root.querySelector('[data-part="zero-state"]')?.textContent || '',
          visibleSections: [...root.querySelectorAll('imp-section')].filter((s) => !s.hidden).length,
          legacyCount: root.querySelectorAll('[data-part="status-bar"], [data-part="know-section"], [data-part="in-motion-section"]').length,
          badgeHidden: !b || b.hidden,
        };
      `);
      assert.ok(info.zero.includes('Nothing needs you'));
      assert.equal(info.visibleSections, 0);
      assert.equal(info.legacyCount, 0);
      assert.equal(info.badgeHidden, true);
      assert.deepEqual(errors, []);
    } finally {
      await slim.stop();
    }
  });

  it('4. unified decision cards (card + pre-S1 fallbacks), triage Reject vs Hide, Clear wait + Undo, draft-fill option chips, inline reply (IME + SSE preserveDom + rollback), and safe <imp-markdown> thread context', async () => {
    const now = Date.now();
    const ov = (id: string) => [
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
      { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
    ];
    let fixture: Record<string, unknown> = {
      ok: true,
      schema_version: 1,
      store_id: 'default',
      viewer_principal: 'human:owner',
      now_ms: now,
      head_seq: 90,
      state_version: 1,
      plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
      decide_count: 5,
      decide_truncated: false,
      snoozed_count: 0,
      dismissed_count: 0,
      next_expiry_ms: null,
      decide: [
        {
          id: 'decision:thread:th-prose',
          revision: 'r1:p1',
          kind: 'decision',
          source: 'swarm',
          priority: 1,
          blocks_count: 2,
          since_ms: now - 600_000,
          age_ms: 600_000,
          title: 'Choose navigation badge behavior',
          summary: 'Keep numeric counter or switch to dot...',
          options: [
            'Option A: live counter with per-channel breakdown across desktop and mobile navigation bars without clipping',
            'Option B: dot only',
          ],
          default_option: 'Option B: dot only',
          route: '/?view=chat&thread=th-prose',
          links: { thread_id: 'th-prose', channel: 'ops', message_ids: ['m-wait-1'] },
          reply_target: { method: 'POST', path: '/api/reply', field: 'body', thread_id: 'th-prose', channel: 'ops', source_view: 'brief' },
          card: {
            kind_label: 'Decision',
            source_label: '#ops',
            origin_title: 'Nav badge RFC',
            requested_by: 'lead',
            why_it_matters: 'Unblocks 2 mobile nav slices.',
            question: 'Keep numeric counter or switch to dot?',
            recommendation: 'Option B: dot only',
            action_hint: 'Click an option chip to draft or write a reply below.',
          },
          actions: [
            { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
            { id: 'clear_wait', label: 'Clear wait', door: 'two_way', method: 'POST', path: '/api/nodes/m-wait-1/waiting', body: { remove: ['human:owner'] } },
            ...ov('decision:thread:th-prose'),
          ],
          detail: {},
        },
        {
          id: 'decision:task:t-opt',
          revision: 'r1:o1',
          kind: 'decision',
          source: 'tasks',
          priority: 1,
          blocks_count: 0,
          since_ms: now - 500_000,
          age_ms: 500_000,
          title: 'Default channel syntax',
          summary: 'Pick default prefix',
          options: ['>ch', '#ch'],
          default_option: '>ch',
          route: '/?view=tasks&task=t-opt',
          links: { task_id: 't-opt' },
          actions: [
            { id: 'option:0', label: '>ch', door: 'two_way', method: 'POST', path: '/api/tasks/t-opt/decide', body: { answer: '>ch' }, primary: true },
            { id: 'option:1', label: '#ch', door: 'two_way', method: 'POST', path: '/api/tasks/t-opt/decide', body: { answer: '#ch' } },
            ...ov('decision:task:t-opt'),
          ],
          detail: { decision: { question: 'Use >ch or #ch?' } },
        },
        {
          id: 'approval:inbox:inb-raw',
          revision: 'r1:a1',
          kind: 'approval',
          source: 'inbox',
          priority: 0,
          blocks_count: 1,
          since_ms: now - 300_000,
          age_ms: 300_000,
          title: '@worker Allow `git push` on prod',
          summary: 'Command: `git push origin main`',
          route: '/?view=chat',
          links: { inbox_id: 'inb-raw' },
          actions: [
            { id: 'allow', label: 'Allow', door: 'one_way', method: 'POST', path: '/api/inbox/inb-raw/respond', body: { decision: 'allow' }, primary: true, confirm: { title: 'Allow?', message: 'Push to prod', confirm_label: 'Allow' } },
            { id: 'deny', label: 'Deny', door: 'two_way', method: 'POST', path: '/api/inbox/inb-raw/respond', body: { decision: 'deny' } },
            ...ov('approval:inbox:inb-raw'),
          ],
          detail: { latest_message: '**literal** `<script>alert(1)</script>` command' },
        },
        {
          id: 'blocked:suite:rt-eff',
          revision: 'r1:h1',
          kind: 'blocked',
          source: 'flywheel',
          priority: 2,
          blocks_count: 0,
          since_ms: now - 900_000,
          age_ms: 900_000,
          title: 'Runtime Efficiency suite errored',
          summary: 'Stale runner timeout before fix',
          route: '/?view=flywheel&tab=health&focus=rt-eff',
          links: { suite_id: 'rt-eff' },
          actions: [
            { id: 'run', label: 'Run', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run', body: { suite_id: 'rt-eff' }, primary: true },
            ...ov('blocked:suite:rt-eff'),
          ],
          detail: { gate: 'triage' },
        },
        {
          id: 'triage:binding:b-rej',
          revision: 'r1:t1',
          kind: 'triage',
          source: 'flywheel',
          priority: 2,
          blocks_count: 0,
          since_ms: now - 1_200_000,
          age_ms: 1_200_000,
          title: '2 canary rollbacks: UI probe',
          summary: '2 canary rollbacks: UI probe',
          route: '/?view=flywheel&tab=triage&focus=b-rej',
          links: { binding_id: 'b-rej' },
          actions: [
            { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-rej', body: { action: 'accept' }, primary: true },
            { id: 'reject', label: 'Reject', door: 'one_way', method: 'POST', path: '/api/flywheel/triage/b-rej', body: { action: 'reject' }, confirm: { title: 'Reject proposal?', message: 'Closes external proposal.', confirm_label: 'Reject' } },
            ...ov('triage:binding:b-rej'),
          ],
          detail: {
            context: {
              kind_label: 'Shift-left guard',
              source_label: 'Canary',
              why_it_matters: 'UI probe flaked twice in 24h.',
              recommendation: 'Add deterministic ready check.',
              downsides: 'Adds 1.2s to verify.',
            },
          },
        },
      ],
    };

    const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
    let nextReplyErr = false;
    let priorDecide: unknown[] | null = null;
    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        fulfill(rid, 200, fixture, [{ name: 'etag', value: `W/"s2-${fixture['state_version']}"` }]);
        return true;
      }
      if (req.method === 'GET' && u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'th-prose') {
        fulfill(rid, 200, {
          ok: true,
          root: { id: 'th-prose', owner: 'agent:lead', body: { body: 'Initial **context** with `inline_code`.', created_at: now - 700_000 } },
          replies: [
            { id: 'm-wait-1', owner: 'agent:lead', body: { body: 'Please pick **Option A** or **Option B**.\n<script>window.__xss=1</script><img src=x onerror="window.__xss=2">', created_at: now - 600_000 } },
          ],
        });
        return true;
      }
      if (req.method === 'POST' || req.method === 'PATCH') {
        const body = req.postData ? JSON.parse(req.postData) as Record<string, unknown> : {};
        posts.push({ path: u.pathname, body });
        if (u.pathname === '/api/reply' && nextReplyErr) {
          nextReplyErr = false;
          fulfill(rid, 500, { error: 'inline-reply-500' });
          return true;
        }
        const cur = fixture['decide'] as Array<{ id: string }>;
        if (u.pathname === '/api/nodes/m-wait-1/waiting' && Array.isArray(body['add'])) {
          if (priorDecide) fixture = { ...fixture, decide: priorDecide, decide_count: priorDecide.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (u.pathname === '/api/nodes/m-wait-1/waiting') {
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== 'decision:thread:th-prose');
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (u.pathname === '/api/reply') {
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== 'decision:thread:th-prose');
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (u.pathname === '/api/flywheel/triage/b-rej') {
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== 'triage:binding:b-rej');
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        } else if (u.pathname === '/api/tasks/t-opt/decide') {
          priorDecide = cur;
          const next = cur.filter((d) => d.id !== 'decision:task:t-opt');
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        }
        fulfill(rid, 200, { ok: true, state_version: fixture['state_version'] });
        return true;
      }
      return false;
    };

    try {
      errors.length = 0;
      await setVp(443, 862, true);
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length === 5`, '5 unified Brief cards');

      // Optional visual screenshot capture at 443x862 dark when IMP_BRIEF_SCREENSHOT_PATH is set.
      const shotPath = process.env['IMP_BRIEF_SCREENSHOT_PATH'];
      if (shotPath) {
        const cap = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(shotPath, Buffer.from(String(cap['data'] ?? ''), 'base64'));
      }

      // Verify card badges (non-blocking Health check is warn, approval text unstripped, triage fallback lines rendered),
      // BR2 S1 aligned 2-column fields leading with Decide:/Fix:, recommended-first Options:, compact 32px painted
      // coarse buttons inside >= 44x44px hit boxes, consistent icons, and cold-boot components-extra.css attachment.
      const cards = await ev<{
        healthTone: string; healthCardTone: string; healthLabel: string; apprTitle: string;
        triWhy: string; triFix: string; triTrade: string; proseAux: string; proseOrder: string[];
        ltrTextSpread: number; rtlTextSpread: number; minKeyFs: number; clippedKeys: number;
        whyClamp: string; promptClamp: string; promptBg: string; whyBg: string; headerGap: number;
        minSecTrigH: number; btnPaintedHs: number[]; btnHitHs: number[]; btnClips: string[]; missingIcons: number;
        maxH: number; ovX: number; hasExtraCss: boolean; mainCursor: string; cardTag: string;
      }>(`
        const root = document.querySelector('[data-widget="swarm.brief"]');
        const hc = root.querySelector('[data-item-id="blocked:suite:rt-eff"]');
        const hb = hc?.querySelector('imp-badge');
        const ap = root.querySelector('[data-item-id="approval:inbox:inb-raw"] [data-part="card-title"]');
        const tri = root.querySelector('[data-item-id="triage:binding:b-rej"]');
        const prose = root.querySelector('[data-item-id="decision:thread:th-prose"]');
        const main0 = root.querySelector('.imp-decision-card-main');
        const hs = [...root.querySelectorAll('.sb-row')].map((r) => r.getBoundingClientRect().height);
        const visLines = [...prose.querySelectorAll('.imp-decision-card-fields > .imp-decision-card-line')].filter((e) => !e.hidden);
        const ltrLefts = visLines.map((l) => l.querySelector('.imp-decision-card-text').getBoundingClientRect().left);
        const keys = [...root.querySelectorAll('.imp-decision-card-fields > .imp-decision-card-line:not([hidden]) > .imp-decision-card-key')];
        const minKeyFs = Math.min(...keys.map((k) => parseFloat(getComputedStyle(k).fontSize)));
        const clippedKeys = keys.filter((k) => k.scrollWidth > k.clientWidth + 1).length;
        const whyTxt = prose.querySelector('[data-part="card-why"] > .imp-decision-card-text');
        const promptEl = prose.querySelector('[data-part="card-prompt"]');
        const promptTxt = promptEl.querySelector(':scope > .imp-decision-card-text');
        const hd = prose.querySelector('.imp-decision-card-header');
        const secTrigs = [...root.querySelectorAll('imp-section:not([hidden]) > [data-part="header"] [data-part="trigger"]')];
        const btns = [...root.querySelectorAll('.imp-decision-card-actions > imp-button')].filter((b) => !b.hidden);
        const btnPaintedHs = btns.map((b) => {
          const cs = getComputedStyle(b);
          return Math.round(b.getBoundingClientRect().height - parseFloat(cs.borderTopWidth) - parseFloat(cs.borderBottomWidth));
        });
        document.documentElement.dir = 'rtl';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const rtlRights = visLines.map((l) => l.querySelector('.imp-decision-card-text').getBoundingClientRect().right);
        document.documentElement.removeAttribute('dir');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          healthTone: hb?.getAttribute('tone') || '',
          healthCardTone: hc?.dataset.tone || '',
          healthLabel: (hb?.textContent || '').trim(),
          apprTitle: ap?.textContent || '',
          triWhy: tri?.querySelector('[data-part="card-why"]')?.textContent || '',
          triFix: tri?.querySelector('[data-part="card-prompt"]')?.textContent || '',
          triTrade: tri?.querySelector('[data-part="card-aux"]')?.textContent || '',
          proseAux: prose?.querySelector('[data-part="card-aux"]')?.textContent || '',
          proseOrder: visLines.map((l) => l.dataset.part || ''),
          ltrTextSpread: Math.max(...ltrLefts) - Math.min(...ltrLefts),
          rtlTextSpread: Math.max(...rtlRights) - Math.min(...rtlRights),
          minKeyFs,
          clippedKeys,
          whyClamp: getComputedStyle(whyTxt).webkitLineClamp,
          promptClamp: getComputedStyle(promptTxt).webkitLineClamp,
          promptBg: getComputedStyle(promptEl).backgroundColor,
          whyBg: getComputedStyle(prose.querySelector('[data-part="card-why"]')).backgroundColor,
          headerGap: parseFloat(getComputedStyle(hd).columnGap || getComputedStyle(hd).gap),
          minSecTrigH: Math.min(...secTrigs.map((t) => t.getBoundingClientRect().height)),
          btnPaintedHs,
          btnHitHs: btns.map((b) => b.getBoundingClientRect().height),
          btnClips: btns.map((b) => getComputedStyle(b).backgroundClip),
          missingIcons: btns.filter((b) => !b.querySelector('imp-icon svg')).length,
          maxH: Math.max(...hs),
          ovX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          hasExtraCss: Boolean(document.querySelector('link[data-imp-ui-extra-bundle]')),
          mainCursor: main0 ? getComputedStyle(main0).cursor : '',
          cardTag: tri?.tagName || '',
        };
      `);
      assert.equal(cards.hasExtraCss, true, 'cold /?view=brief attaches components-extra.css');
      assert.equal(cards.cardTag, 'IMP-DECISION-CARD', 'Brief row renders shared <imp-decision-card>');
      assert.equal(cards.mainCursor, 'pointer', 'decision_card.css styles apply on cold boot');
      assert.equal(cards.healthTone, 'warn', 'non-blocking health suite uses warn tone');
      assert.equal(cards.healthCardTone, 'warn', 'non-blocking health suite sets card data-tone=warn');
      assert.equal(cards.healthLabel, 'Health check');
      assert.equal(cards.apprTitle, '@worker Allow `git push` on prod', 'approval title stays unstripped');
      assert.match(cards.triWhy, /^Why: UI probe flaked twice in 24h\.$/);
      assert.match(cards.triFix, /^Fix: Add deterministic ready check\.$/);
      assert.match(cards.triTrade, /^Trade-off: Adds 1\.2s to verify\.$/);
      assert.match(cards.proseAux, /^Options: Option B: dot only \(rec\) \/ Option A: live counter/, 'recommended option leads Options: line');
      assert.deepEqual(cards.proseOrder, ['card-prompt', 'card-why', 'card-aux', 'card-origin'], 'Decide:/Fix: leads field order');
      assert.ok(cards.ltrTextSpread <= 1, `LTR value column aligned (spread=${cards.ltrTextSpread})`);
      assert.ok(cards.rtlTextSpread <= 1, `RTL value column aligned (spread=${cards.rtlTextSpread})`);
      assert.ok(cards.minKeyFs >= 11, `key font-size ${cards.minKeyFs} >= 11px`);
      assert.equal(cards.clippedKeys, 0, '0 clipped field key labels');
      assert.equal(cards.whyClamp, '2', 'Why clamps to 2 lines at 443x862');
      assert.equal(cards.promptClamp, '2', 'Decide clamps to 2 lines at 443x862');
      assert.notEqual(cards.promptBg, cards.whyBg, 'primary Decide: line has distinct tint cue');
      assert.ok(cards.headerGap >= 8, `badge-to-meta header gap ${cards.headerGap} >= 8px`);
      assert.ok(cards.minSecTrigH >= 44, `coarse section trigger height ${cards.minSecTrigH} >= 44px`);
      for (const hh of cards.btnHitHs) assert.ok(hh >= 44, `coarse action button hit height ${hh} >= 44px`);
      for (const ph of cards.btnPaintedHs) assert.ok(ph >= 30 && ph <= 32, `coarse action button painted height ${ph} in 30..32px`);
      assert.ok(cards.btnClips.every((c) => c === 'padding-box'), `coarse buttons use padding-box: ${cards.btnClips.join(',')}`);
      assert.equal(cards.missingIcons, 0, 'every visible card action button renders a consistent leading icon');
      assert.ok(cards.maxH <= 260, `443x862 populated card height ${cards.maxH} <= 260`);
      assert.equal(cards.ovX, 0, '0px horizontal overflow at 443x862');

      // forced-colors: active disables the 6px transparent padding-box border ring and outlines the primary line.
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fc = await ev<{ borderTop: number; promptOutline: string }>(`
        await new Promise((r) => requestAnimationFrame(r));
        const btn = document.querySelector('[data-item-id="decision:thread:th-prose"] .imp-decision-card-actions > imp-button');
        const pr = document.querySelector('[data-item-id="decision:thread:th-prose"] [data-part="card-prompt"]');
        return { borderTop: parseFloat(getComputedStyle(btn).borderTopWidth), promptOutline: getComputedStyle(pr).outlineStyle };
      `);
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      assert.equal(fc.borderTop, 1, 'forced-colors: active avoids thick 6px opaque border on coarse buttons');
      assert.equal(fc.promptOutline, 'solid', 'forced-colors: active outlines primary Decide: line');

      // Switch to desktop split for interactive detail tests and confirm @container drives narrow clamp at 1440px viewport.
      await setVp(1440, 900, false);
      const cq = await ev<{ wideClamp: string; narrowClamp: string; auxWideClamp: string; auxNarrowClamp: string; narrowFlexGrow: string; desktopMaxH: number }>(`
        const root = document.querySelector('[data-widget="swarm.brief"]');
        const prose = root.querySelector('[data-item-id="decision:thread:th-prose"]');
        const whyTxt = prose.querySelector('[data-part="card-why"] > .imp-decision-card-text');
        const auxTxt = prose.querySelector('[data-part="card-aux"] > .imp-decision-card-text');
        const btn = prose.querySelector('.imp-decision-card-actions > imp-button');
        const wideClamp = getComputedStyle(whyTxt).webkitLineClamp;
        const auxWideClamp = getComputedStyle(auxTxt).webkitLineClamp;
        const desktopMaxH = Math.max(...[...root.querySelectorAll('.sb-row')].map((r) => r.getBoundingClientRect().height));
        prose.style.maxInlineSize = '427px';
        await new Promise((r) => requestAnimationFrame(r));
        const narrowClamp = getComputedStyle(whyTxt).webkitLineClamp;
        const auxNarrowClamp = getComputedStyle(auxTxt).webkitLineClamp;
        const narrowFlexGrow = getComputedStyle(btn).flexGrow;
        prose.style.removeProperty('max-inline-size');
        await new Promise((r) => requestAnimationFrame(r));
        return { wideClamp, narrowClamp, auxWideClamp, auxNarrowClamp, narrowFlexGrow, desktopMaxH };
      `);
      assert.equal(cq.wideClamp, 'none', 'wide desktop card wraps Why cleanly without 1-line clamp');
      assert.equal(cq.auxWideClamp, 'none', 'wide desktop card wraps Options cleanly without 1-line clamp');
      assert.equal(cq.narrowClamp, '2', '@container applies 2-line clamp inside narrow 427px card even on 1440px viewport');
      assert.equal(cq.auxNarrowClamp, '2', '@container applies 2-line clamp to Options/Origin inside narrow 427px card');
      assert.equal(cq.narrowFlexGrow, '1', '@container stretches action buttons inside narrow 427px card');
      assert.ok(cq.desktopMaxH <= 260, `1440x900 populated 4-field card height ${cq.desktopMaxH} <= 260`);

      // Triage Reject dispatches real binding reject action behind one_way confirm gate (NOT /api/brief/actions dismiss).
      posts.length = 0;
      await clickSel('[data-item-id="triage:binding:b-rej"] [data-action="secondary"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'triage Reject one_way confirm gate');
      await clickSel('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor(`!document.querySelector('[data-item-id="triage:binding:b-rej"]')`, 'triage Reject removed row');
      assert.equal(posts.some((p) => p.path === '/api/flywheel/triage/b-rej' && p.body['action'] === 'reject'), true, 'Reject dispatched real triage reject endpoint');
      assert.equal(posts.some((p) => p.path === '/api/brief/actions'), false, 'Reject must not call /api/brief/actions dismiss');

      // Decision Clear wait posts to clear_wait.path with Undo restoring item.
      posts.length = 0;
      await clickSel('[data-item-id="decision:thread:th-prose"] [data-action="clear-wait"]');
      await waitFor(`!document.querySelector('[data-item-id="decision:thread:th-prose"]')`, 'Clear wait removed row');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Clear wait')))`, 'Clear wait Undo toast');
      assert.equal(posts.some((p) => p.path === '/api/nodes/m-wait-1/waiting' && Array.isArray(p.body['remove'])), true, 'Clear wait called node waiting endpoint');
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Clear wait')).triggerUndo();`);
      await waitFor(`Boolean(document.querySelector('[data-item-id="decision:thread:th-prose"]')) && Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.message || '').includes('Restored')))`, 'Clear wait Undo restored item & settled');
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Clicking Reply on prose decision opens detail, prefills recommended option draft when empty, focuses inline reply, shows packet/actions/reply ABOVE <imp-markdown> thread context,
      // renders waiting badge + safe Markdown (0 XSS), draft-fill option chip sends 0 HTTP requests, IME Enter sends 0 requests,
      // SSE preserveDom preserves draft + focus, failed reply preserves draft + error toast, and successful Enter reply auto-advances.
      posts.length = 0;
      await clickSel('[data-item-id="decision:thread:th-prose"] [data-action="primary"]');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:thread:th-prose' && document.activeElement === document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')`, 'Reply opened detail & focused inline reply');
      assert.equal(posts.length, 0, 'prose Reply prefill sends 0 HTTP requests');
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'Go with Option B: dot only', 'prose Reply prefills recommended option draft when empty');
      await waitFor(`Boolean(document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-thread"] imp-markdown strong'))`, '<imp-markdown> rendered thread context');

      const detShotPath = process.env['IMP_BRIEF_DETAIL_SCREENSHOT_PATH'];
      if (detShotPath) {
        await setVp(443, 862, true);
        const cap = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(detShotPath, Buffer.from(String(cap['data'] ?? ''), 'base64'));
        await setVp(1440, 900, false);
      }

      const detCheck = await ev<{
        aboveThread: boolean; hintText: string; xss: unknown; scripts: number; waitingCount: number;
        sumHidden: boolean; crumb: string; chipTitle: string; chipFitsLtr: boolean;
      }>(`
        const det = document.querySelector('[data-widget="swarm.brief_detail"]');
        const rf = det.querySelector('[data-part="reply-form"]').getBoundingClientRect();
        const th = det.querySelector('[data-part="detail-thread"]').getBoundingClientRect();
        const chipsBox = det.querySelector('[data-part="option-chips"]');
        const chip0 = chipsBox.querySelector('[data-option-index="0"]');
        const br = chipsBox.getBoundingClientRect();
        const cr = chip0.getBoundingClientRect();
        return {
          aboveThread: rf.bottom <= th.top + 4,
          hintText: det.querySelector('[data-part="reply-hint"]')?.textContent || '',
          xss: window.__xss ?? null,
          scripts: det.querySelectorAll('[data-part="detail-thread"] script, [data-part="detail-thread"] img[onerror]').length,
          waitingCount: det.querySelectorAll('[data-part="detail-thread"] .sb-msg[data-waiting="true"]').length,
          sumHidden: Boolean(det.querySelector('[data-part="detail-summary"]')?.hidden),
          crumb: document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent?.trim() || '',
          chipTitle: chip0?.getAttribute('title') || '',
          chipFitsLtr: cr.left >= br.left - 1 && cr.right <= br.right + 1,
        };
      `);
      assert.equal(detCheck.aboveThread, true, 'action/reply zone renders above Thread context');
      assert.equal(detCheck.hintText, 'Click an option chip to draft or write a reply below.');
      assert.equal(detCheck.xss, null, 'Markdown thread context executes 0 XSS');
      assert.equal(detCheck.scripts, 0, 'Markdown thread context injects 0 script/onerror tags');
      assert.equal(detCheck.waitingCount, 1, 'waiting message marked via links.message_ids');
      assert.equal(detCheck.sumHidden, true, 'ellipsis-truncated summary repeating question is hidden');
      assert.equal(detCheck.crumb, 'Choose navigation badge behavior', '1440x900 topbar breadcrumb shows readable title, not raw item ID');
      assert.ok(detCheck.chipTitle.startsWith('Option A: live counter'), 'draft-option chip exposes full title');
      assert.equal(detCheck.chipFitsLtr, true, 'long draft-option chip stays inside option-chips bounds in LTR');

      // Check RTL chip containment at 1440x900 and readable breadcrumb at 443x862.
      const rtlFits = await ev<boolean>(`
        document.documentElement.dir = 'rtl';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const det = document.querySelector('[data-widget="swarm.brief_detail"]');
        const br = det.querySelector('[data-part="option-chips"]').getBoundingClientRect();
        const cr = det.querySelector('[data-part="option-chips"] [data-option-index="0"]').getBoundingClientRect();
        document.documentElement.removeAttribute('dir');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return cr.left >= br.left - 1 && cr.right <= br.right + 1;
      `);
      assert.equal(rtlFits, true, 'long draft-option chip stays inside option-chips bounds in RTL');
      await setVp(443, 862, true);
      assert.equal(
        await ev<string>(`return document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent?.trim() || '';`),
        'Choose navigation badge behavior',
        '443x862 topbar breadcrumb shows readable title, not raw item ID',
      );
      await setVp(1440, 900, false);

      // Clicking draft-fill option chip prefills inline reply and sends 0 HTTP requests.
      await clickSel('[data-widget="swarm.brief_detail"] [data-part="option-chips"] [data-option-index="1"]');
      assert.equal(posts.length, 0, 'prose option chip sends 0 HTTP requests');
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'Go with Option B: dot only');

      // IME composing Enter must NOT submit.
      await ev(`const i = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]'); i.focus(); i.dispatchEvent(new Event('compositionstart')); i.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true, cancelable: true })); i.dispatchEvent(new Event('compositionend'));`);
      await sleep(50);
      assert.equal(posts.length, 0, 'IME Enter sends 0 HTTP requests');

      // SSE/refresh preserveDom keeps open detail + inline reply draft + focus.
      fixture = { ...fixture, state_version: Number(fixture['state_version']) + 1 };
      await ev(`
        const u = performance.getEntriesByType('resource').map((r) => r.name).find((n) => /\\/brief\\.js(?:\\?|$)/.test(n));
        const m = await import(u);
        await m.getBriefController(document)?.refresh({ invalidate: true });
      `);
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'Go with Option B: dot only', 'SSE refresh preserved inline reply draft');
      assert.equal(await ev<boolean>(`return document.activeElement === document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]');`), true, 'SSE refresh preserved inline reply focus');

      // Failed inline reply preserves draft & shows error toast.
      allowHttpErr = true;
      nextReplyErr = true;
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="submit-reply"]');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && ((t.textContent || '') + ' ' + (t.description || '') + ' ' + (t.message || '')).includes('inline-reply-500')))`, 'failed inline reply error toast');
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'Go with Option B: dot only', 'failed inline reply preserved draft');
      allowHttpErr = false;

      // Successful inline reply via Enter key clears draft, calls /api/reply, and auto-advances in [...waiting, ...attention] order.
      await ev(`document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.focus();`);
      await pressKey('Enter', 'Enter', 13, 0, '\r');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-opt'`, 'inline reply auto-advanced to next waiting item');
      assert.equal(posts.some((p) => p.path === '/api/reply' && p.body['body'] === 'Go with Option B: dot only'), true);
      // Short recommendation ">ch" renders in detail-packet even when question mentions ">ch".
      assert.ok(
        (await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-packet"]')?.textContent || '';`)).includes('Recommended: >ch'),
        'exact recommendation dedup keeps short >ch in detail-packet',
      );

      // Detail close (×) unwinds item, clears topbar breadcrumb, and restores focus to .imp-decision-card-main with 0 stuck inert/scroll-lock.
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="close-brief-detail"]');
      await waitFor(`!new URLSearchParams(location.search).get('item') && document.activeElement === document.querySelector('[data-item-id="decision:task:t-opt"] .imp-decision-card-main')`, '× close restored focus to .imp-decision-card-main');
      assert.equal(
        await ev<string>(`return document.querySelector('#pane-topbar [data-part="breadcrumb-current"]')?.textContent?.trim() || '';`),
        'Brief',
        'closing detail clears topbar breadcrumb back to Brief',
      );
      assert.equal(await ev<boolean>(`return !document.body.inert && !document.documentElement.hasAttribute('data-scroll-locked');`), true, '0 stuck inert/scroll-lock');

      // Keyboard Tab order traverses card .imp-decision-card-main -> 3 action buttons cleanly without nested interactive traps.
      const tabSeq: string[] = [];
      for (let i = 0; i < 3; i++) {
        await pressKey('Tab', 'Tab', 9);
        tabSeq.push(await ev<string>(`return document.activeElement?.getAttribute('data-action') || document.activeElement?.className || '';`));
      }
      assert.deepEqual(tabSeq, ['primary', 'open-options', 'snooze'], 'Tab order walks card action bar cleanly');

      // Approval detail renders Thread context as plain text <p> (no <imp-markdown>, unstripped literal text).
      await clickSel('[data-item-id="approval:inbox:inb-raw"] .imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'approval:inbox:inb-raw'`, 'approval detail open');
      const apprDet = await ev<{ mdCount: number; text: string }>(`
        const th = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="detail-thread"]');
        return { mdCount: th.querySelectorAll('imp-markdown').length, text: th.textContent || '' };
      `);
      assert.equal(apprDet.mdCount, 0, 'approval thread context stays plain text');
      assert.ok(apprDet.text.includes('**literal** `<script>alert(1)</script>` command'));

      // Structured option:0 button invokes action directly.
      posts.length = 0;
      await clickSel('[data-item-id="decision:task:t-opt"] [data-action="primary"]');
      await waitFor(`!document.querySelector('[data-item-id="decision:task:t-opt"]')`, 'structured option:0 resolved card');
      assert.equal(posts.some((p) => p.path === '/api/tasks/t-opt/decide' && p.body['answer'] === '>ch'), true);
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      allowHttpErr = false;
    }
  });

  it('5. task-512: pins Brief Waiting on me -> Needs attention & detail Thread context across 1440/443/375, LTR/RTL, light/dark & iOS', async () => {
    const now = Date.now();
    const ov = (id: string) => [
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
      { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
    ];
    const mkItem = (idx: number, kind: 'decision' | 'triage'): Record<string, unknown> => ({
      id: `${kind}:task:st-${idx}`,
      revision: `r1:st-${idx}`,
      kind,
      source: kind === 'decision' ? 'tasks' : 'flywheel',
      priority: 1,
      blocks_count: 0,
      since_ms: now - idx * 60_000,
      age_ms: idx * 60_000,
      title: `${kind === 'decision' ? 'Decision' : 'Triage'} sticky item #${idx}`,
      summary: `Sticky scroll test body for item #${idx} verifying opaque header and zero bleed-through.`,
      route: '/?view=tasks',
      links: { task_id: `st-${idx}`, thread_id: idx === 1 ? 'th-sticky' : undefined },
      actions: [
        { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', body: {}, primary: true },
        ...ov(`${kind}:task:st-${idx}`),
      ],
      detail: { question: `Confirm option for item #${idx}?` },
    });
    const stickyFix = makeRichFixture(now, {
      decide_count: 16,
      decide: [
        ...Array.from({ length: 8 }, (_, i) => mkItem(i + 1, 'decision')),
        ...Array.from({ length: 8 }, (_, i) => mkItem(i + 9, 'triage')),
      ],
      active: Array.from({ length: 24 }, (_, i) => ({
        id: `task-st-a-${i}`, title: `Active sticky task ${i + 1}`, status: 'in_progress',
        status_label: 'In progress', tone: 'accent', source: 'chat_tasks', priority: 2,
        updated_at_ms: now - i * 60_000, route: `/?view=chat&thread=th-sticky&channel=main`,
      })),
    });
    const longReplies = Array.from({ length: 14 }, (_, i) => ({
      id: `m-st-${i}`,
      owner: 'agent:lead',
      body: { body: `Thread context message ${i + 1} with enough vertical content to scroll past the Thread context header.`, created_at: now - (20 - i) * 60_000 },
    }));
    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        fulfill(rid, 200, stickyFix, [{ name: 'etag', value: 'W/"sticky-1"' }]);
        return true;
      }
      if (req.method === 'GET' && u.pathname === '/api/feed' && u.searchParams.get('thread_root_id') === 'th-sticky') {
        fulfill(rid, 200, { ok: true, root: longReplies[0], replies: longReplies.slice(1) });
        return true;
      }
      return false;
    };
    try {
      for (const vp of [
        { w: 1440, h: 900, mobile: false, dir: 'ltr', scheme: 'dark', ios: false },
        { w: 443, h: 862, mobile: true, dir: 'ltr', scheme: 'light', ios: true },
        { w: 375, h: 812, mobile: true, dir: 'rtl', scheme: 'dark', ios: false },
      ] as const) {
        await setVp(vp.w, vp.h, vp.mobile);
        await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
        await waitFor(`document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length >= 16`, `brief sticky rows ${vp.w}`);
        const probe = await ev<{
          wStuck: string; wBg: string; wBorder: string; wOutline: string;
          aStuck: string; wAfterPush: string;
          anchoredScroll: number; beforeCollapseScroll: number;
          docOv: number; scrOv: number;
          iosTop: number;
        }>(`
          const r = document.documentElement;
          r.dir = ${JSON.stringify(vp.dir)};
          r.dataset.scheme = ${JSON.stringify(vp.scheme)};
          r.style.colorScheme = ${JSON.stringify(vp.scheme)};
          if (${vp.ios}) { r.dataset.impHost = 'ios'; r.style.setProperty('--imp-reserve-top', '24px'); }
          else { delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top'); }
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          const root = document.querySelector('[data-widget="swarm.brief"]');
          const scr = root.querySelector('[data-part="scroll"]');
          const wSec = root.querySelector('[data-part="waiting-section"]');
          const aSec = root.querySelector('[data-part="active-section"]');
          const wHdr = wSec.querySelector(':scope > [data-part="header"]');
          const aHdr = aSec.querySelector(':scope > [data-part="header"]');
          const wTrig = wHdr.querySelector('[data-part="trigger"]');

          // Pin Waiting on me
          scr.scrollTop = 180;
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const wStuck = wHdr.dataset.impStickyStuck || '';
          const wCs = getComputedStyle(wHdr);
          const wBg = wCs.backgroundColor;
          const wBorder = wCs.borderBottomWidth;
          wTrig.focus({ preventScroll: true });
          const wOutline = getComputedStyle(wTrig).outlineOffset;
          const iosTop = Math.round(wHdr.getBoundingClientRect().top - scr.getBoundingClientRect().top);

          // Collapse while stuck -> anchors back near section top
          const beforeCollapseScroll = scr.scrollTop;
          wSec.toggle(false);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const anchoredScroll = scr.scrollTop;
          wSec.toggle(true);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          // Push-off to Needs attention
          scr.scrollTop = Math.max(0, aSec.offsetTop + 120);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const aStuck = aHdr.dataset.impStickyStuck || '';
          const wAfterPush = wHdr.dataset.impStickyStuck || '';

          return {
            wStuck, wBg, wBorder, wOutline, aStuck, wAfterPush,
            anchoredScroll, beforeCollapseScroll,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scrOv: scr.scrollWidth - scr.clientWidth,
            iosTop,
          };
        `);
        assert.equal(probe.wStuck, 'true', `${vp.w}x${vp.h}: Waiting on me pins on scroll`);
        assert.notEqual(probe.wBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: opaque sticky bg`);
        assert.notEqual(probe.wBorder, '0px', `${vp.w}x${vp.h}: stuck divider present`);
        assert.ok(Number.parseFloat(probe.wOutline) <= 0, `${vp.w}x${vp.h}: unclipped focus outline-offset (${probe.wOutline})`);
        assert.ok(probe.anchoredScroll < probe.beforeCollapseScroll, `${vp.w}x${vp.h}: collapse-while-stuck anchors scroll`);
        assert.equal(probe.aStuck, 'true', `${vp.w}x${vp.h}: Needs attention pins after push-off`);
        assert.equal(probe.wAfterPush, 'false', `${vp.w}x${vp.h}: Waiting on me unsticks after push-off`);
        assert.equal(probe.docOv, 0, `${vp.w}x${vp.h}: 0px doc overflow`);
        assert.equal(probe.scrOv, 0, `${vp.w}x${vp.h}: 0px scroller overflow`);

        // Open detail item and verify Thread context pins on scroll.
        await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief&item=decision:task:st-1` });
        await waitFor(`document.querySelectorAll('[data-widget="swarm.brief_detail"] .sb-msg').length >= 10`, `brief detail thread ${vp.w}`);
        const detProbe = await ev<{ detailStuck: string; detailBg: string; detailBorder: string; scrOv: number }>(`
          const dRoot = document.querySelector('[data-widget="swarm.brief_detail"]');
          const dScr = dRoot.querySelector('[data-part="detail-scroll"]');
          const thSec = dRoot.querySelector('[data-part="detail-thread"]');
          const thH = thSec.querySelector(':scope > .sb-h');
          dScr.scrollTop = Math.min(dScr.scrollHeight - dScr.clientHeight, thSec.offsetTop + 140);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const cs = getComputedStyle(thH);
          return {
            detailStuck: thH.dataset.impStickyStuck || '',
            detailBg: cs.backgroundColor,
            detailBorder: cs.borderBottomWidth,
            scrOv: dScr.scrollWidth - dScr.clientWidth,
          };
        `);
        assert.equal(detProbe.detailStuck, 'true', `${vp.w}x${vp.h}: detail Thread context pins`);
        assert.notEqual(detProbe.detailBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: detail Thread context opaque bg`);
        assert.notEqual(detProbe.detailBorder, '0px', `${vp.w}x${vp.h}: detail Thread context stuck divider`);
        assert.equal(detProbe.scrOv, 0, `${vp.w}x${vp.h}: detail 0px overflow`);
      }
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      await ev(`const r = document.documentElement; r.dir = 'ltr'; delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top');`).catch(() => {});
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('6. BR2 S3: <imp-scroll> PTR, inline Options <imp-menu> round-trip & SSE cleanup, 4-slot LTR/RTL swipe, one_way gate, prose draft preservation & reduced motion', async () => {
    const now = Date.now();
    const ov = (id: string) => [
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
      { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
    ];
    const mkS3Decide = (): Array<Record<string, unknown>> => [
      {
        id: 'decision:task:t-opt',
        revision: 'r1:s3-opt',
        kind: 'decision',
        source: 'tasks',
        priority: 1,
        blocks_count: 1,
        since_ms: now - 500_000,
        age_ms: 500_000,
        title: 'Choose default channel prefix',
        summary: 'Pick default prefix',
        options: ['>ch', '#ch'],
        default_option: '>ch',
        route: '/?view=tasks&task=t-opt',
        links: { task_id: 't-opt', thread_id: 'th-opt', channel: 'ops' },
        reply_target: { method: 'POST', path: '/api/reply', field: 'body', thread_id: 'th-opt', channel: 'ops', source_view: 'brief' },
        card: { kind_label: 'Decision', source_label: '#ops', question: 'Use >ch or #ch?', recommendation: '>ch' },
        actions: [
          { id: 'option:0', label: '>ch', door: 'two_way', method: 'POST', path: '/api/tasks/t-opt/decide', body: { answer: '>ch' }, primary: true },
          { id: 'option:1', label: '#ch', door: 'two_way', method: 'POST', path: '/api/tasks/t-opt/decide', body: { answer: '#ch' } },
          { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true },
          ...ov('decision:task:t-opt'),
        ],
        detail: {},
      },
      {
        id: 'decision:thread:th-prose',
        revision: 'r1:s3-prose',
        kind: 'decision',
        source: 'swarm',
        priority: 1,
        blocks_count: 2,
        since_ms: now - 600_000,
        age_ms: 600_000,
        title: 'Choose navigation badge behavior',
        summary: 'Keep numeric counter or dot?',
        options: ['Option A: live counter', 'Option B: dot only'],
        default_option: 'Option B: dot only',
        route: '/?view=chat&thread=th-prose',
        links: { thread_id: 'th-prose', channel: 'ops', message_ids: ['m-w1'] },
        reply_target: { method: 'POST', path: '/api/reply', field: 'body', thread_id: 'th-prose', channel: 'ops', source_view: 'brief' },
        card: { kind_label: 'Decision', source_label: '#ops', question: 'Numeric counter or dot?', recommendation: 'Option B: dot only' },
        actions: [
          { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
          { id: 'clear_wait', label: 'Clear wait', door: 'two_way', method: 'POST', path: '/api/nodes/m-w1/waiting', body: { remove: ['human:owner'] } },
          ...ov('decision:thread:th-prose'),
        ],
        detail: {},
      },
      {
        id: 'approval:inbox:inb-raw',
        revision: 'r1:s3-appr',
        kind: 'approval',
        source: 'inbox',
        priority: 0,
        blocks_count: 1,
        since_ms: now - 300_000,
        age_ms: 300_000,
        title: 'Allow git push on prod',
        summary: 'Command: git push origin main',
        route: '/?view=chat',
        links: { inbox_id: 'inb-raw' },
        actions: [
          { id: 'allow', label: 'Allow', door: 'one_way', method: 'POST', path: '/api/inbox/inb-raw/respond', body: { decision: 'allow' }, primary: true, confirm: { title: 'Allow?', message: 'Push to prod', confirm_label: 'Allow' } },
          { id: 'allow_session', label: 'Allow session', door: 'one_way', method: 'POST', path: '/api/inbox/inb-raw/respond', body: { decision: 'allow_session' }, confirm: { title: 'Allow session?', message: 'Session grant', confirm_label: 'Allow session' } },
          { id: 'deny', label: 'Deny', door: 'two_way', method: 'POST', path: '/api/inbox/inb-raw/respond', body: { decision: 'deny' } },
          ...ov('approval:inbox:inb-raw'),
        ],
        detail: {},
      },
      {
        id: 'blocked:suite:rt-eff',
        revision: 'r1:s3-blk',
        kind: 'blocked',
        source: 'flywheel',
        priority: 2,
        blocks_count: 0,
        since_ms: now - 900_000,
        age_ms: 900_000,
        title: 'Runtime Efficiency suite errored',
        summary: 'Stale runner timeout',
        route: '/?view=flywheel',
        links: { suite_id: 'rt-eff' },
        actions: [
          { id: 'retry', label: 'Retry', door: 'two_way', method: 'POST', path: '/api/flywheel/health/run', body: { suite_id: 'rt-eff' }, primary: true },
          ...ov('blocked:suite:rt-eff'),
        ],
        detail: { gate: 'triage' },
      },
      {
        id: 'triage:binding:b-rej',
        revision: 'r1:s3-tri',
        kind: 'triage',
        source: 'flywheel',
        priority: 2,
        blocks_count: 0,
        since_ms: now - 1_200_000,
        age_ms: 1_200_000,
        title: '2 canary rollbacks: UI probe',
        summary: 'UI probe flaked twice',
        route: '/?view=flywheel',
        links: { binding_id: 'b-rej' },
        actions: [
          { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-rej', body: { action: 'accept' }, primary: true },
          { id: 'reject', label: 'Reject', door: 'one_way', method: 'POST', path: '/api/flywheel/triage/b-rej', body: { action: 'reject' }, confirm: { title: 'Reject proposal?', message: 'Closes external proposal.', confirm_label: 'Reject' } },
          ...ov('triage:binding:b-rej'),
        ],
        detail: {},
      },
    ];

    let fixture: Record<string, unknown> = makeRichFixture(now, { decide_count: 5, decide: mkS3Decide(), state_version: 1 });
    let briefGets = 0;
    let nextOptStatus: { code: number; error: string } | null = null;
    const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
    const removed = new Map<string, Record<string, unknown>>();

    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        briefGets++;
        fulfill(rid, 200, fixture, [{ name: 'etag', value: `W/"s3-${fixture['state_version']}"` }]);
        return true;
      }
      if (req.method === 'GET' && u.pathname === '/api/feed') {
        fulfill(rid, 200, { ok: true, root: { id: 'r1', owner: 'agent:lead', body: { body: 'Context', created_at: now - 60_000 } }, replies: [] });
        return true;
      }
      if (req.method === 'POST' || req.method === 'PATCH') {
        const body = req.postData ? JSON.parse(req.postData) as Record<string, unknown> : {};
        posts.push({ path: u.pathname, body });
        if (u.pathname === '/api/tasks/t-opt/decide' && nextOptStatus) {
          const st = nextOptStatus; nextOptStatus = null;
          fulfill(rid, st.code, { error: st.error });
          return true;
        }
        const cur = fixture['decide'] as Array<Record<string, unknown>>;
        const removeId = (id: string): void => {
          const hit = cur.find((x) => x['id'] === id);
          if (hit) removed.set(id, hit);
          const next = cur.filter((x) => x['id'] !== id);
          fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
        };
        const restoreId = (id: string): void => {
          const hit = removed.get(id);
          if (hit && !cur.some((x) => x['id'] === id)) {
            const next = [...cur, hit];
            fixture = { ...fixture, decide: next, decide_count: next.length, state_version: Number(fixture['state_version']) + 1 };
          }
        };
        if (u.pathname === '/api/brief/actions') {
          const act = String(body['action'] ?? ''), id = String(body['item_id'] ?? '');
          if (act === 'snooze' || act === 'dismiss') removeId(id);
          else if (act === 'unsnooze' || act === 'undismiss') restoreId(id);
        } else if (u.pathname === '/api/nodes/m-w1/waiting') {
          if (Array.isArray(body['remove'])) removeId('decision:thread:th-prose');
          else if (Array.isArray(body['add'])) restoreId('decision:thread:th-prose');
        } else if (u.pathname === '/api/tasks/t-opt/decide') {
          removeId('decision:task:t-opt');
        } else if (u.pathname === '/api/inbox/inb-raw/respond') {
          removeId('approval:inbox:inb-raw');
        } else if (u.pathname === '/api/flywheel/triage/b-rej') {
          removeId('triage:binding:b-rej');
        } else if (u.pathname === '/api/flywheel/health/run') {
          removeId('blocked:suite:rt-eff');
        }
        fulfill(rid, 200, { ok: true, state_version: fixture['state_version'] });
        return true;
      }
      return false;
    };

    const swipeRow = async (
      itemId: string,
      dx: number,
      opts: { targetSel?: string; hold?: boolean; pointerId?: number; trailingClick?: boolean } = {},
    ): Promise<{
      swiping: string; side: string; tier: string; armed: string; reduced: string;
      label: string; tf: string; wrapRadius: string; surfBg: string; restBg: string; rootBg: string;
      endTf: string; endX: number; endY: number; detachedOnClick: boolean;
    }> => ev(`
      const row = document.querySelector('[data-widget="swarm.brief"] .sb-sw[data-key="' + ${JSON.stringify(itemId)} + '"]');
      if (!row) throw new Error('missing swipe wrapper ' + ${JSON.stringify(itemId)});
      const surf = row.querySelector('imp-decision-card.sb-row');
      const target = ${JSON.stringify(opts.targetSel ?? '')} ? row.querySelector(${JSON.stringify(opts.targetSel ?? '')}) : row.querySelector('button.imp-decision-card-main');
      if (!target) throw new Error('missing swipe target for ' + ${JSON.stringify(itemId)});
      target.scrollIntoView({ block: 'center' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const r = target.getBoundingClientRect();
      const root = document.querySelector('section.swarm-br');
      const restBg = getComputedStyle(surf).backgroundColor;
      const pid = ${opts.pointerId ?? 31};
      const dx = ${dx};
      const x0 = dx >= 0 ? Math.max(40, r.left + 44) : Math.min(window.innerWidth - 40, r.right - 44);
      const y0 = r.top + Math.min(28, r.height / 2);
      const step1 = dx >= 0 ? 12 : -12;
      target.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, isPrimary: true, pointerId: pid, pointerType: 'touch', clientX: x0, clientY: y0 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: pid, pointerType: 'touch', clientX: x0 + step1, clientY: y0 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: pid, pointerType: 'touch', clientX: x0 + step1 + dx, clientY: y0 }));
      await new Promise((r) => requestAnimationFrame(r));
      const mid = {
        swiping: row.dataset.swiping || '',
        side: row.dataset.swipeSide || '',
        tier: row.dataset.swipeTier || '',
        armed: row.dataset.swipeArmed || '',
        reduced: row.dataset.swipeReduced || '',
        label: row.querySelector('[data-part="swipe-label"]')?.textContent || '',
        tf: surf.style.transform || '',
        wrapRadius: getComputedStyle(row).borderTopLeftRadius,
        surfBg: getComputedStyle(surf).backgroundColor,
        restBg,
        rootBg: getComputedStyle(root).backgroundColor,
        endTf: '',
        endX: x0 + step1 + dx,
        endY: y0,
        detachedOnClick: false,
      };
      if (!${Boolean(opts.hold)}) {
        window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, isPrimary: true, pointerId: pid, pointerType: 'touch', clientX: x0 + step1 + dx, clientY: y0 }));
        if (${Boolean(opts.trailingClick)}) {
          target.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        }
        await new Promise((r) => requestAnimationFrame(r));
        if (${Boolean(opts.trailingClick)}) {
          for (let i = 0; i < 4 && target.isConnected; i++) await new Promise((r) => requestAnimationFrame(r));
          mid.detachedOnClick = !target.isConnected;
          target.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
        }
        mid.endTf = surf.style.transform || '';
      }
      return mid;
    `);

    const releaseHold = async (itemId: string, pointerId = 31): Promise<void> => {
      await ev(`
        window.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true, cancelable: true, isPrimary: true, pointerId: ${pointerId}, pointerType: 'touch', clientX: 60, clientY: 120 }));
        await new Promise((r) => requestAnimationFrame(r));
      `);
      void itemId;
    };

    try {
      errors.length = 0;
      await setVp(443, 862, true);
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length === 5`, '5 S3 rows mounted');

      // 1) <imp-scroll> contract + onRefresh / PTR + vertical scroll does not arm swipe.
      const scrInfo = await ev<{ tag: string; ovY: string; ovX: string; hasOnRefresh: boolean; scrOvX: number; docOvX: number }>(`
        const scr = document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]');
        const cs = getComputedStyle(scr);
        return {
          tag: scr.tagName,
          ovY: cs.overflowY,
          ovX: cs.overflowX,
          hasOnRefresh: typeof scr.onRefresh === 'function',
          scrOvX: scr.scrollWidth - scr.clientWidth,
          docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.equal(scrInfo.tag, 'IMP-SCROLL', 'Brief scroller is <imp-scroll>');
      assert.equal(scrInfo.ovY, 'auto');
      assert.equal(scrInfo.ovX, 'hidden', 'no overflow-x: clip on Brief <imp-scroll>');
      assert.equal(scrInfo.hasOnRefresh, true, '<imp-scroll>.onRefresh wired');
      assert.equal(scrInfo.scrOvX, 0, '0px scroller overflow with scrollbar-gutter: stable at 443x862');
      assert.equal(scrInfo.docOvX, 0, '0px doc overflow at 443x862');

      const getsBeforePtr = briefGets;
      await ev(`await document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]').refresh();`);
      assert.ok(briefGets > getsBeforePtr, '<imp-scroll>.refresh() triggers ctl.refresh({ invalidate: true })');

      // Vertical touch drag on main does not arm horizontal swipe.
      const vertSwiping = await ev<string>(`
        const row = document.querySelector('[data-widget="swarm.brief"] .sb-sw[data-key="decision:task:t-opt"]');
        const main = row.querySelector('button.imp-decision-card-main');
        const r = main.getBoundingClientRect();
        const x0 = r.left + 80, y0 = r.top + 20;
        main.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: x0, clientY: y0 }));
        window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: x0 + 4, clientY: y0 + 16 }));
        window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: x0 + 6, clientY: y0 + 90 }));
        const s = row.dataset.swiping || '';
        window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 41, pointerType: 'touch', clientX: x0 + 6, clientY: y0 + 90 }));
        return s;
      `);
      assert.equal(vertSwiping, '', 'vertical touch drag must not arm swipe');

      // Dragging an action imp-button must never start a swipe.
      const btnSwipe = await swipeRow('decision:task:t-opt', 110, { targetSel: '[data-action="primary"]', pointerId: 42 });
      assert.equal(btnSwipe.swiping, '', 'dragging nested action imp-button never starts swipe');
      assert.equal(posts.length, 0, 'dragging action button sends 0 POSTs');

      // Optional mid-swipe screenshots at 443x862 (terminal-one-dark, default light, default dark RTL).
      const shotDir = process.env['IMP_BRIEF_SWIPE_SHOT_DIR'];
      if (shotDir) {
        mkdirSync(shotDir, { recursive: true });
        const snapShot = async (file: string, itemId: string, dx: number, pid: number): Promise<void> => {
          await swipeRow(itemId, dx, { hold: true, pointerId: pid });
          const cap = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(shotDir, file), Buffer.from(String(cap['data'] ?? ''), 'base64'));
          await releaseHold(itemId, pid);
        };
        await snapShot('tod-dark-ltr-short-right.png', 'decision:task:t-opt', 100, 71);
        await snapShot('tod-dark-ltr-long-right.png', 'decision:thread:th-prose', 210, 72);
        await snapShot('tod-dark-ltr-short-left.png', 'blocked:suite:rt-eff', -100, 73);
        await snapShot('tod-dark-ltr-long-left.png', 'triage:binding:b-rej', -210, 74);

        await ev(`document.documentElement.dataset.theme = 'default'; document.documentElement.dataset.scheme = 'light'; document.documentElement.style.colorScheme = 'light'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        await snapShot('default-light-ltr-short-right.png', 'decision:task:t-opt', 100, 75);
        await snapShot('default-light-ltr-long-left.png', 'triage:binding:b-rej', -210, 76);

        await ev(`document.documentElement.dataset.theme = 'default'; document.documentElement.dataset.scheme = 'dark'; document.documentElement.style.colorScheme = 'dark'; document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        await snapShot('default-dark-rtl-short-right.png', 'decision:task:t-opt', -100, 77);
        await snapShot('default-dark-rtl-long-left.png', 'triage:binding:b-rej', 210, 78);

        await ev(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark'; document.documentElement.style.colorScheme = 'dark'; document.documentElement.removeAttribute('dir'); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      }

      // 2) Inline Options <imp-menu> round-trip: inner-icon tap, re-tap close, 3rd reopen, outside tap, Escape + focus restore,
      //    swipe blocked while menu open, switching to Snooze, 409 rollback, option select, Reply in detail…, and SSE slot repurpose cleanup.
      const optBtn = '[data-item-id="decision:task:t-opt"] [data-action="open-options"]';
      const optIcon = `${optBtn} imp-icon`;
      await clickSel(optIcon);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu open 1');
      assert.equal(await ev<string | null>(`return document.querySelector(${JSON.stringify(optBtn)})?.getAttribute('aria-expanded');`), 'true');
      const optLabels = await ev<string[]>(`return [...document.querySelectorAll('[data-part="brief-options-menu"] [role="menuitem"]')].map((e) => (e.textContent || '').trim());`);
      assert.deepEqual(optLabels, ['>ch (rec)', '#ch', 'Reply in detail\u2026'], 'Options menu lists all option:i with (rec) plus Reply in detail…');

      // 2nd tap on inner icon closes; 3rd tap reopens.
      await clickSel(optIcon);
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu re-tap close');
      assert.equal(await ev<string | null>(`return document.querySelector(${JSON.stringify(optBtn)})?.getAttribute('aria-expanded');`), 'false');
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu reopen 3');

      // Swiping while Options menu is open must be blocked (dismisses menu with 0 swipe / 0 POSTs).
      const blockedSwipe = await swipeRow('decision:thread:th-prose', 110, { pointerId: 43 });
      assert.equal(blockedSwipe.swiping, '', 'swiping blocked while Options menu is open');
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'outside swipe pointerdown dismissed Options menu');

      // Reopen -> outside click closes; reopen -> Escape closes and restores focus with 0 stuck inert/scroll-lock.
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu reopen for outside click');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 20, y: 760 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 20, y: 760, button: 'left', clickCount: 1, buttons: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 20, y: 760, button: 'left', clickCount: 1 });
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu outside close');
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu open for Esc');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options menu Esc close');
      assert.equal(
        await ev<boolean>(`return document.activeElement === document.querySelector(${JSON.stringify(optBtn)}) && !document.body.inert && !document.documentElement.hasAttribute('data-scroll-locked');`),
        true,
        'Options menu Esc restores focus & leaves 0 stuck inert/scroll-lock',
      );

      // Switching between Options and Snooze (<imp-menu> outside-click swallow: 1st tap dismisses Options, 2nd tap opens Snooze).
      const snzBtn = '[data-item-id="decision:task:t-opt"] [data-action="snooze"]';
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options open before switch');
      await clickSel(snzBtn);
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, '1st tap on Snooze dismisses Options menu');
      await clickSel(snzBtn);
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, '2nd tap opens Snooze menu');
      // Swiping while Snooze menu is open is also blocked.
      const blockedSnzSwipe = await swipeRow('decision:thread:th-prose', 110, { pointerId: 44 });
      assert.equal(blockedSnzSwipe.swiping, '', 'swiping blocked while Snooze menu is open');
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'outside swipe dismissed Snooze menu');

      // Reply in detail… opens detail focused on reply-input with 0 POSTs.
      posts.length = 0;
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options open for Reply in detail');
      await clickSel('[data-part="brief-options-menu"] [data-item-id="reply-detail"]');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:task:t-opt' && document.activeElement === document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')`, 'Reply in detail… opened detail & focused reply');
      assert.equal(posts.length, 0, 'Reply in detail… sends 0 POSTs');
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="close-brief-detail"]');
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'detail closed');

      // Selecting option:1 with 409 rolls back row and shows conflict toast; retry 200 resolves row.
      allowHttpErr = true;
      nextOptStatus = { code: 409, error: 'stale-version-409' };
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options open for 409');
      await clickSel('[data-part="brief-options-menu"] [data-item-id="option:1"]');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && ((t.textContent || '') + ' ' + (t.description || '') + ' ' + (t.message || '')).includes('stale-version-409')))`, '409 conflict toast');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-item-id="decision:task:t-opt"]'));`), true, '409 rolled back t-opt');
      allowHttpErr = false;

      // SSE repurposing e.sec from open-options -> clear-wait hides open Options menu AND strips aria-haspopup/expanded/controls.
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options open before SSE repurpose');
      const savedOptItem = (fixture['decide'] as Array<Record<string, unknown>>).find((x) => x['id'] === 'decision:task:t-opt')!;
      fixture = {
        ...fixture,
        state_version: Number(fixture['state_version']) + 1,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((x) => x['id'] !== 'decision:task:t-opt' ? x : {
          ...x,
          revision: 'r1:s3-opt-repurposed',
          actions: [
            { id: 'reply', label: 'Reply', door: 'two_way', method: 'POST', path: '/api/reply', requires_input: true, primary: true },
            { id: 'clear_wait', label: 'Clear wait', door: 'two_way', method: 'POST', path: '/api/nodes/m-opt/waiting', body: { remove: ['human:owner'] } },
            ...ov('decision:task:t-opt'),
          ],
        }),
      };
      await ev(`await document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]').refresh();`);
      await waitFor(`!document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'SSE repurpose hid open Options menu');
      const ariaAfterRepurpose = await ev<{ action: string; hasPopup: string | null; expanded: string | null; controls: string | null }>(`
        const b = document.querySelector('[data-item-id="decision:task:t-opt"] [data-action="clear-wait"]');
        return {
          action: b?.dataset.action || '',
          hasPopup: b?.getAttribute('aria-haspopup') ?? null,
          expanded: b?.getAttribute('aria-expanded') ?? null,
          controls: b?.getAttribute('aria-controls') ?? null,
        };
      `);
      assert.deepEqual(ariaAfterRepurpose, { action: 'clear-wait', hasPopup: null, expanded: null, controls: null }, 'repurposed e.sec stripped menu aria-*');

      // Restore structured t-opt, select option:1 (200) -> 0 ms removal + POST /api/tasks/t-opt/decide.
      fixture = {
        ...fixture,
        state_version: Number(fixture['state_version']) + 1,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((x) => x['id'] === 'decision:task:t-opt' ? savedOptItem : x),
      };
      await ev(`await document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]').refresh();`);
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(optBtn)}))`, 'structured t-opt restored');
      posts.length = 0;
      await clickSel(optBtn);
      await waitFor(`document.querySelector('[data-part="brief-options-menu"]')?.hasAttribute('open')`, 'Options open for 200 select');
      await clickSel('[data-part="brief-options-menu"] [data-item-id="option:1"]');
      await waitFor(`!document.querySelector('[data-item-id="decision:task:t-opt"]')`, 'option:1 removed row');
      assert.equal(posts.some((p) => p.path === '/api/tasks/t-opt/decide' && p.body['answer'] === '#ch'), true);
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // 3) 4-slot swipe tests: mid-swipe styling, click suppression, prose draft prefill & existing-draft preservation,
      //    long-right Clear wait + Undo, short-left Snooze Tomorrow + Undo, long-left Hide + Undo, one_way confirm gate cancel, RTL & reduced motion.
      posts.length = 0;
      const proseShort = await swipeRow('decision:thread:th-prose', 100, { pointerId: 45 });
      assert.equal(proseShort.swiping, 'true');
      assert.equal(proseShort.side, 'start');
      assert.equal(proseShort.tier, 'short');
      assert.equal(proseShort.armed, 'true');
      assert.equal(proseShort.label, 'Reply');
      assert.notEqual(proseShort.wrapRadius, '0px', 'swipe wrapper matches card border-radius');
      assert.equal(proseShort.surfBg, proseShort.restBg, 'mid-swipe card preserves resting --imp-surface-2 without flashing');
      assert.notEqual(proseShort.surfBg, proseShort.rootBg, 'mid-swipe card keeps --imp-surface-2 distinct from .swarm-br --imp-surface-1');
      assert.equal(proseShort.endTf, '', 'surface reset after commit');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:thread:th-prose' && document.activeElement === document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')`, 'prose short-right swipe opened detail');
      assert.equal(posts.length, 0, 'prose short-right swipe sends 0 POSTs');
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'Go with Option B: dot only');

      // Overwrite draft manually -> close detail -> swipe again -> existing draft MUST be preserved.
      await ev(`
        const inp = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]');
        inp.value = 'My custom decision note';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="close-brief-detail"]');
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'detail closed before re-swipe');
      await swipeRow('decision:thread:th-prose', 100, { pointerId: 46 });
      await waitFor(`new URLSearchParams(location.search).get('item') === 'decision:thread:th-prose'`, 'prose re-swipe opened detail');
      assert.equal(await ev<string>(`return document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-input"]')?.value || '';`), 'My custom decision note', 'existing user draft preserved on prose swipe');
      assert.equal(posts.length, 0);
      await clickSel('[data-widget="swarm.brief_detail"] [data-action="close-brief-detail"]');
      await waitFor(`!new URLSearchParams(location.search).get('item')`, 'detail closed');

      // Long-right swipe on prose decision -> Clear wait + Undo restores clean swipe state.
      posts.length = 0;
      const cwSwipe = await swipeRow('decision:thread:th-prose', 215, { pointerId: 47 });
      assert.equal(cwSwipe.tier, 'long');
      assert.equal(cwSwipe.label, 'Clear wait');
      await waitFor(`!document.querySelector('[data-item-id="decision:thread:th-prose"]')`, 'long-right Clear wait removed row');
      assert.equal(posts.some((p) => p.path === '/api/nodes/m-w1/waiting' && Array.isArray(p.body['remove'])), true);
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), null, 'releasing swipe on main suppressed click (detail not opened)');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Clear wait')))`, 'Clear wait Undo toast');
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Clear wait')).triggerUndo();`);
      await waitFor(`Boolean(document.querySelector('[data-item-id="decision:thread:th-prose"]'))`, 'Clear wait Undo restored row');
      assert.equal(await ev<string>(`return document.querySelector('[data-item-id="decision:thread:th-prose"]')?.style.transform || '';`), '', 'restored row has clean 0px transform');
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Short-left swipe on blocked item -> instant 1-step Snooze Tomorrow 9 AM (no menu) + Undo.
      posts.length = 0;
      const snzSwipe = await swipeRow('blocked:suite:rt-eff', -100, { pointerId: 48 });
      assert.equal(snzSwipe.side, 'end');
      assert.equal(snzSwipe.tier, 'short');
      assert.equal(snzSwipe.label, 'Tomorrow 9 AM');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open'));`), false, 'short-left Snooze skips menu');
      await waitFor(`!document.querySelector('[data-item-id="blocked:suite:rt-eff"]')`, 'short-left Snooze hid row');
      const snzPost = posts.find((p) => p.path === '/api/brief/actions' && p.body['action'] === 'snooze');
      assert.ok(snzPost && typeof snzPost.body['until_ms'] === 'number' && snzPost.body['until_ms'] > now + 4 * 3_600_000, 'Snooze Tomorrow 9 AM posted future until_ms');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed (Tomorrow 9 AM)')))`, 'Snooze Tomorrow 9 AM Undo toast');
      await ev(`[...document.querySelectorAll('imp-toast[undo]')].find((t) => !t.dismissed && (t.message || '').includes('Snoozed (Tomorrow 9 AM)')).triggerUndo();`);
      await waitFor(`Boolean(document.querySelector('[data-item-id="blocked:suite:rt-eff"]'))`, 'Snooze Undo restored blocked row');
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Long-left swipe on blocked item stays on Snooze (Hide/dismiss is retired) and never posts dismiss.
      posts.length = 0;
      const longEnd = await swipeRow('blocked:suite:rt-eff', -215, { hold: true, pointerId: 49 });
      assert.equal(longEnd.side, 'end');
      assert.equal(longEnd.tier, 'short');
      assert.equal(longEnd.label, 'Tomorrow 9 AM');
      await releaseHold('blocked:suite:rt-eff', 49);
      assert.equal(posts.some((p) => p.body['action'] === 'dismiss'), false);

      // Approval one_way short-right swipe opens <imp-confirm-gate>; Escape cancel sends 0 POSTs and keeps row at 0px.
      posts.length = 0;
      const apprSwipe = await swipeRow('approval:inbox:inb-raw', 100, { pointerId: 50 });
      assert.equal(apprSwipe.label, 'Allow');
      assert.equal(apprSwipe.endTf, '', 'one_way swipe resets surface before confirm gate');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'one_way swipe opened confirm gate');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('imp-confirm-gate[open]')`, 'confirm gate cancelled');
      assert.equal(posts.length, 0, 'cancelled one_way swipe sends 0 POSTs');
      assert.equal(await ev<boolean>(`const r = document.querySelector('[data-item-id="approval:inbox:inb-raw"]'); return Boolean(r) && !r.style.transform;`), true, 'cancelled approval row intact at 0px');

      // Approval 3-action long-left swipe ([allow, allow_session, deny]) arms & commits Deny (never allow_session),
      // and trailing clicks (both immediate and fired directly on the detached main button after the P1 rAF flush) must not open detail.
      posts.length = 0;
      const denySwipe = await swipeRow('approval:inbox:inb-raw', -215, { pointerId: 55, trailingClick: true });
      assert.equal(denySwipe.side, 'end');
      assert.equal(denySwipe.tier, 'long');
      assert.equal(denySwipe.label, 'Deny', 'approval long-left must arm Deny, never Allow session');
      assert.equal(denySwipe.detachedOnClick, true, '0 ms optimistic hide detached main before trailing click');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('imp-confirm-gate[open]'));`), false, 'Deny must not open allow_session confirm gate');
      await waitFor(`!document.querySelector('[data-item-id="approval:inbox:inb-raw"]')`, 'approval Deny removed row');
      assert.equal(posts.some((p) => p.path === '/api/inbox/inb-raw/respond' && p.body['decision'] === 'deny'), true, 'approval long-left posted deny');
      assert.equal(posts.some((p) => p.body['decision'] === 'allow_session'), false, 'approval long-left never posted allow_session');
      assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('item');`), null, 'detached-row trailing click must not open detail');
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Triage one_way long-left swipe (Reject) opens <imp-confirm-gate>; Escape cancel sends 0 POSTs.
      posts.length = 0;
      const rejSwipe = await swipeRow('triage:binding:b-rej', -215, { pointerId: 51 });
      assert.equal(rejSwipe.label, 'Reject');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'triage Reject one_way opened confirm gate');
      await pressKey('Escape', 'Escape', 27);
      await waitFor(`!document.querySelector('imp-confirm-gate[open]')`, 'triage Reject cancelled');
      assert.equal(posts.length, 0, 'cancelled triage Reject sends 0 POSTs');

      // Mid-drag SSE door change (two_way -> one_way on same action id) drops commit on pointerup.
      posts.length = 0;
      const doorHold = await swipeRow('triage:binding:b-rej', 100, { hold: true, pointerId: 56 });
      assert.equal(doorHold.label, 'Accept');
      fixture = {
        ...fixture,
        state_version: Number(fixture['state_version']) + 1,
        decide: (fixture['decide'] as Array<Record<string, unknown>>).map((x) => x['id'] !== 'triage:binding:b-rej' ? x : {
          ...x,
          revision: 'r1:s3-tri-door',
          actions: (x['actions'] as Array<Record<string, unknown>>).map((a) => a['id'] === 'accept'
            ? { ...a, door: 'one_way', confirm: { title: 'Accept?', message: 'External dispatch', confirm_label: 'Accept' } }
            : a),
        }),
      };
      const doorMid = await ev<{ stillSwiping: string; updatedDoor: string }>(`
        await document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]').refresh();
        const outer = document.querySelector('[data-widget="swarm.brief"] .sb-sw[data-key="triage:binding:b-rej"]');
        const pri = outer?.querySelector('[data-action="primary"]');
        for (let i = 0; i < 4 && pri?.dataset.door !== 'one_way'; i++) await new Promise((r) => requestAnimationFrame(r));
        const snap = { stillSwiping: outer?.dataset.swiping || '', updatedDoor: pri?.dataset.door || '' };
        window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, isPrimary: true, pointerId: 56, pointerType: 'touch', clientX: ${doorHold.endX}, clientY: ${doorHold.endY} }));
        await new Promise((r) => requestAnimationFrame(r));
        return snap;
      `);
      assert.deepEqual(doorMid, { stillSwiping: 'true', updatedDoor: 'one_way' }, 'swipe stayed active while live action door changed to one_way');
      assert.equal(posts.length, 0, 'mid-drag door change suppresses stale swipe commit');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('imp-confirm-gate[open]'));`), false, 'mid-drag door change drops commit before confirm gate');
      assert.equal(await ev<boolean>(`const r = document.querySelector('[data-item-id="triage:binding:b-rej"]'); return Boolean(r) && !r.style.transform;`), true, 'row stays intact at 0px after dropped commit');

      // RTL mirroring: physically left (dx < 0) arms start.short with negative translate3d; physically right (dx > 0) arms end.short with positive translate3d.
      await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const rtlStart = await swipeRow('blocked:suite:rt-eff', -100, { hold: true, pointerId: 52 });
      assert.equal(rtlStart.side, 'start', 'RTL drag left arms start');
      assert.equal(rtlStart.tier, 'short');
      assert.equal(rtlStart.label, 'Retry');
      assert.match(rtlStart.tf, /^translate3d\(-\d+px, 0px, 0px\)$|^translate3d\(-\d+px, 0, 0\)$/, `RTL start translates negatively: ${rtlStart.tf}`);
      await releaseHold('blocked:suite:rt-eff', 52);

      const rtlEnd = await swipeRow('blocked:suite:rt-eff', 100, { hold: true, pointerId: 53 });
      assert.equal(rtlEnd.side, 'end', 'RTL drag right arms end');
      assert.equal(rtlEnd.tier, 'short');
      assert.equal(rtlEnd.label, 'Tomorrow 9 AM');
      assert.match(rtlEnd.tf, /^translate3d\(\d+px, 0px, 0px\)$|^translate3d\(\d+px, 0, 0\)$/, `RTL end translates positively: ${rtlEnd.tf}`);
      await releaseHold('blocked:suite:rt-eff', 53);
      await ev(`document.documentElement.removeAttribute('dir'); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);

      // Reduced motion: data-swipe-reduced="true", reveal label shown, 0 translate3d.
      await ev(`document.documentElement.dataset.motion = 'none'; await new Promise((r) => requestAnimationFrame(r));`);
      const redMid = await swipeRow('blocked:suite:rt-eff', -100, { hold: true, pointerId: 54 });
      assert.equal(redMid.reduced, 'true', 'reduced motion sets data-swipe-reduced');
      assert.equal(redMid.label, 'Tomorrow 9 AM', 'reduced motion shows reveal banner label');
      assert.equal(redMid.tf, '', 'reduced motion applies 0 translate3d');
      await releaseHold('blocked:suite:rt-eff', 54);
      await ev(`delete document.documentElement.dataset.motion; await new Promise((r) => requestAnimationFrame(r));`);

      // forced-colors: active keeps selected mid-swipe .sb-row background at Canvas (not Highlight).
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      const fcSwipe = await ev<{ selBg: string; unselBg: string; canvasBg: string; highlightBg: string }>(`
        const outer = document.querySelector('[data-widget="swarm.brief"] .sb-sw[data-key="blocked:suite:rt-eff"]');
        const row = outer.querySelector('.sb-row');
        const prevSel = row.dataset.selected;
        const probe = document.createElement('div');
        document.body.appendChild(probe);
        probe.style.backgroundColor = 'Canvas';
        const canvasBg = getComputedStyle(probe).backgroundColor;
        probe.style.backgroundColor = 'Highlight';
        const highlightBg = getComputedStyle(probe).backgroundColor;
        probe.remove();
        outer.dataset.swiping = 'true';
        row.dataset.selected = 'false';
        const unselBg = getComputedStyle(row).backgroundColor;
        row.dataset.selected = 'true';
        const selBg = getComputedStyle(row).backgroundColor;
        delete outer.dataset.swiping;
        row.dataset.selected = prevSel ?? 'false';
        return { selBg, unselBg, canvasBg, highlightBg };
      `);
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      assert.equal(fcSwipe.unselBg, fcSwipe.canvasBg, 'forced-colors mid-swipe row uses Canvas');
      assert.equal(fcSwipe.selBg, fcSwipe.canvasBg, 'forced-colors selected mid-swipe row uses Canvas (beats --imp-state-selected)');
      assert.notEqual(fcSwipe.selBg, fcSwipe.highlightBg, 'forced-colors selected mid-swipe row does not paint Highlight');

      // Plain tap on main still opens detail after swiping.
      await clickSel('[data-item-id="blocked:suite:rt-eff"] button.imp-decision-card-main');
      await waitFor(`new URLSearchParams(location.search).get('item') === 'blocked:suite:rt-eff'`, 'plain tap on main still opens detail');
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      allowHttpErr = false;
      await cdp.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => {});
      await ev(`const r = document.documentElement; r.removeAttribute('dir'); delete r.dataset.motion;`).catch(() => {});
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('7. non-resolving blocked actions stay in place with reload-durable cooldown, honest icons, root-cause WHY & 443x862/1440x900 layout', async () => {
    const now = Date.now();
    const ov = (id: string) => [
      { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
      { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
    ];
    let laneKickedAt: number | null = null;
    let taskNudgedAt: number | null = null;
    let taskVersion = 5;
    let nextNudgeErr: { code: number; error: string } | null = null;
    let nextKickErr: { code: number; error: string } | null = null;
    let stateVer = 40;
    let briefGets = 0;
    const posts: Array<{ path: string; body: Record<string, unknown> }> = [];

    const buildFixture = (): Record<string, unknown> => {
      const exps = [
        ...(taskNudgedAt ? [taskNudgedAt + 300_000] : []),
        ...(laneKickedAt ? [laneKickedAt + 120_000] : []),
      ];
      return {
      ok: true,
      schema_version: 1,
      store_id: 'default',
      viewer_principal: 'human:owner',
      now_ms: Date.now(),
      head_seq: 90,
      state_version: stateVer,
      plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
      decide_count: 3,
      decide_truncated: false,
      snoozed_count: 0,
      dismissed_count: 0,
      next_expiry_ms: exps.length ? Math.min(...exps) : null,
      decide: [
        {
          id: 'blocked:lane:promote',
          revision: 'r1:lane-prom-1',
          kind: 'blocked',
          source: 'flywheel',
          priority: 0,
          blocks_count: 2,
          since_ms: now - 3_600_000,
          age_ms: 3_600_000,
          title: 'Deploy halted at revision @5010',
          summary: 'error: cannot update the lock file Cargo.lock because --locked was passed to prevent this',
          route: '/?view=tasks&tab=pipeline',
          links: {},
          actions: [
            {
              id: 'kick_train', label: 'Check for fix', door: 'two_way', method: 'POST',
              path: '/api/flywheel/control', body: { action: 'kick_train', lane: 'promote' },
              primary: true, resolves: false,
            },
            { id: 'open', label: 'Open pipeline', door: 'read', method: 'GET', path: '/?view=tasks&tab=pipeline' },
            ...ov('blocked:lane:promote'),
          ],
          card: {
            kind_label: 'Blocked',
            source_label: 'Flywheel · Pipeline',
            blocks_landing: true,
            why_it_matters: 'error: cannot update the lock file Cargo.lock because --locked was passed to prevent this. Holds 2 submitted changes from deploying.',
            recommendation: 'Fix the build error in a new change, or open Pipeline to override.',
            action_hint: 'Checks whether a newer submitted change fixes the deploy error; keeps this card open while checking.',
          },
          detail: {
            lane: 'promote',
            blocked_culprit_rev: 5010,
            blocked_since_ms: now - 3_600_000,
            updated_at_ms: laneKickedAt ?? (now - 60_000),
            kick_requested_at_ms: laneKickedAt,
            paused: false,
            last_error: 'stage_dev exited 1\nerror: cannot update the lock file Cargo.lock because --locked was passed to prevent this',
          },
        },
        {
          id: 'blocked:task:task-owner-1',
          revision: `r1:task-owner-1-v${taskVersion}`,
          kind: 'blocked',
          source: 'tasks',
          priority: 1,
          blocks_count: 0,
          since_ms: now - 1_800_000,
          age_ms: 1_800_000,
          title: 'Use ephemeral [ui] port = 0 in standalone CLI smoke',
          summary: 'Awaiting explicit owner sign-off for scoped test-only edit.',
          route: '/?view=tasks&task=task-owner-1',
          links: { task_id: 'task-owner-1', thread_id: 'msg-origin-owner-1', channel: 'main' },
          actions: [
            {
              id: 'nudge', label: 'Ping lead', door: 'two_way', method: 'POST',
              path: '/api/tasks/task-owner-1/nudge', body: {}, primary: true, resolves: false,
            },
            { id: 'open', label: 'Open', door: 'read', method: 'GET', path: '/?view=tasks&task=task-owner-1' },
            ...ov('blocked:task:task-owner-1'),
          ],
          card: {
            kind_label: 'Blocked',
            source_label: 'Task · #main',
            origin_title: 'OSS export stability thread',
            requested_by: 'lead',
            why_it_matters: 'Waiting on owner sign-off for scoped test-only edit.',
            recommendation: 'Open the linked thread to review the hold, or ping lead to follow up.',
            action_hint: 'Sends a reminder to lead to investigate; keeps this card open until unblocked.',
          },
          detail: {
            code: 'owner_blocker',
            status: 'blocked',
            last_nudged_at_ms: taskNudgedAt,
            nudge_cooldown_until_ms: taskNudgedAt ? taskNudgedAt + 300_000 : null,
          },
        },
        {
          id: 'blocked:task:task-parked',
          revision: 'r1:task-parked-v1',
          kind: 'blocked',
          source: 'tasks',
          priority: 2,
          blocks_count: 0,
          since_ms: now - 900_000,
          age_ms: 900_000,
          title: 'Parked flaky build task',
          summary: 'Task parked after 3 consecutive failures.',
          route: '/?view=tasks&task=task-parked',
          links: { task_id: 'task-parked', channel: 'main' },
          actions: [
            {
              id: 'retry', label: 'Retry', door: 'two_way', method: 'POST',
              path: '/api/tasks/pipeline/control', body: { action: 'unpark_task', task_id: 'task-parked', expected_version: 2 },
              primary: true,
            },
            ...ov('blocked:task:task-parked'),
          ],
          card: {
            kind_label: 'Parked',
            source_label: 'Task · #main',
            why_it_matters: 'Task parked after 3 consecutive failures.',
            recommendation: 'Inspect the failure reason, then retry once the underlying issue is fixed.',
            action_hint: 'Unparks the task and queues it for a fresh attempt.',
          },
          detail: { code: 'parked', status: 'blocked' },
        },
      ],
    };
    };
    let removedParked = false;
    const currentFixture = (): Record<string, unknown> => {
      const f = buildFixture();
      if (removedParked) {
        const list = (f['decide'] as Array<Record<string, unknown>>).filter((x) => x['id'] !== 'blocked:task:task-parked');
        f['decide'] = list;
        f['decide_count'] = list.length;
      }
      return f;
    };

    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        briefGets++;
        const f = currentFixture();
        fulfill(rid, 200, f, [{ name: 'etag', value: `W/"nr-${stateVer}"` }]);
        return true;
      }
      if (req.method === 'GET' && u.pathname === '/api/feed') {
        fulfill(rid, 200, { ok: true, root: { id: 'msg-origin-owner-1', owner: 'agent:lead', body: { body: 'Origin thread', created_at: now - 60_000 } }, replies: [] });
        return true;
      }
      if (req.method === 'POST') {
        const body = req.postData ? JSON.parse(req.postData) as Record<string, unknown> : {};
        posts.push({ path: u.pathname, body });
        if (u.pathname === '/api/tasks/task-owner-1/nudge') {
          if (nextNudgeErr) {
            const e = nextNudgeErr; nextNudgeErr = null;
            fulfill(rid, e.code, { error: e.error });
            return true;
          }
          taskNudgedAt = Date.now();
          taskVersion++;
          stateVer++;
          fulfill(rid, 200, { ok: true, nudged: true, last_nudged_at_ms: taskNudgedAt, cooldown_until_ms: taskNudgedAt + 300_000 });
          return true;
        }
        if (u.pathname === '/api/flywheel/control') {
          if (nextKickErr) {
            const e = nextKickErr; nextKickErr = null;
            fulfill(rid, e.code, { error: e.error });
            return true;
          }
          laneKickedAt = Date.now();
          stateVer++;
          fulfill(rid, 200, { ok: true, kick_requested_at_ms: laneKickedAt });
          return true;
        }
        if (u.pathname === '/api/tasks/pipeline/control') {
          removedParked = true;
          stateVer++;
          fulfill(rid, 200, { ok: true });
          return true;
        }
      }
      return false;
    };

    try {
      errors.length = 0;
      await setVp(443, 862, true);
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length === 3 && Boolean(document.querySelector('[data-item-id="blocked:task:task-owner-1"]')) && Boolean(document.querySelector('[data-item-id="blocked:lane:promote"]'))`, '3 blocked rows mounted');

      // Verify icons (send for nudge, refresh-cw for kick_train — never check), action_hint title/aria-description, root-cause WHY, and mobile 443x862 layout.
      const mobileAudit = await ev<{
        nudgeIcon: string; kickIcon: string; nudgeTitle: string; nudgeDesc: string;
        promWhy: string; docOvX: number; scrOvX: number; contentRatio: number; minBtnH: number; minBtnW: number;
      }>(`
        const prom = document.querySelector('[data-item-id="blocked:lane:promote"]');
        const tOwn = document.querySelector('[data-item-id="blocked:task:task-owner-1"]');
        const nudgeBtn = tOwn.querySelector('[data-action="primary"]');
        const kickBtn = prom.querySelector('[data-action="primary"]');
        const scr = document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]');
        const btns = [...document.querySelectorAll('[data-widget="swarm.brief"] .sb-row imp-button:not([hidden])')];
        const minBtnH = Math.min(...btns.map((b) => b.getBoundingClientRect().height));
        const minBtnW = Math.min(...btns.map((b) => b.getBoundingClientRect().width));
        return {
          nudgeIcon: nudgeBtn.querySelector('imp-icon')?.getAttribute('name') || '',
          kickIcon: kickBtn.querySelector('imp-icon')?.getAttribute('name') || '',
          nudgeTitle: nudgeBtn.title || '',
          nudgeDesc: nudgeBtn.getAttribute('aria-description') || '',
          promWhy: prom.querySelector('[data-part="card-why"]')?.textContent || '',
          docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          scrOvX: scr.scrollWidth - scr.clientWidth,
          contentRatio: scr.getBoundingClientRect().height / window.innerHeight,
          minBtnH,
          minBtnW,
        };
      `);
      assert.equal(mobileAudit.nudgeIcon, 'send');
      assert.equal(mobileAudit.kickIcon, 'refresh-cw');
      assert.match(mobileAudit.nudgeTitle, /Sends a reminder to lead to investigate/);
      assert.match(mobileAudit.nudgeDesc, /keeps this card open until unblocked/);
      assert.match(mobileAudit.promWhy, /Cargo\.lock because --locked was passed/);
      assert.equal(mobileAudit.docOvX, 0, '0px horizontal doc overflow at 443x862');
      assert.equal(mobileAudit.scrOvX, 0, '0px scroller overflow at 443x862');
      assert.ok(mobileAudit.contentRatio >= 0.65, `mobile content height ratio >= 0.65 (got ${mobileAudit.contentRatio})`);
      assert.ok(mobileAudit.minBtnH >= 44, `coarse hit target height >= 44px (got ${mobileAudit.minBtnH})`);
      assert.ok(mobileAudit.minBtnW >= 44, `coarse hit target width >= 44px (got ${mobileAudit.minBtnW})`);

      const shotDir = process.env['IMP_BRIEF_SHOT_DIR'];
      if (shotDir) {
        mkdirSync(shotDir, { recursive: true });
        const cap443Before = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'brief-443-before.png'), Buffer.from(String(cap443Before['data'] ?? ''), 'base64'));
      }

      // 500 on nudge and 409 on kick_train roll back cleanly without sticking Pinged/Check queued.
      allowHttpErr = true;
      nextNudgeErr = { code: 500, error: 'nudge-500-fail' };
      await clickSel('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.textContent || '').includes('nudge-500-fail')))`, '500 failure toast');
      const after500 = await ev<{ exists: boolean; disabled: boolean; label: string }>(`
        const b = document.querySelector('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]');
        return { exists: Boolean(b), disabled: Boolean(b?.disabled), label: b?.textContent?.trim() || '' };
      `);
      assert.deepEqual(after500, { exists: true, disabled: false, label: 'Ping lead' });

      const getsBefore409 = briefGets;
      nextKickErr = { code: 409, error: 'lane_paused' };
      await clickSel('[data-item-id="blocked:lane:promote"] [data-action="primary"]');
      await waitFor(`Boolean([...document.querySelectorAll('imp-toast')].find((t) => !t.dismissed && (t.textContent || '').includes('lane_paused')))`, '409 conflict toast');
      const after409 = await ev<{ exists: boolean; disabled: boolean; label: string }>(`
        const b = document.querySelector('[data-item-id="blocked:lane:promote"] [data-action="primary"]');
        return { exists: Boolean(b), disabled: Boolean(b?.disabled), label: b?.textContent?.trim() || '' };
      `);
      assert.deepEqual(after409, { exists: true, disabled: false, label: 'Check for fix' });
      for (let i = 0; i < 40 && briefGets <= getsBefore409; i++) await sleep(25);
      assert.ok(briefGets > getsBefore409, '409 on kick_train triggers /api/brief refresh');
      allowHttpErr = false;
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);

      // Successful Ping lead (nudge): stays in place at 0 ms, does not change count, settles to disabled Pinged.
      posts.length = 0;
      await clickSel('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]');
      await waitFor(`(() => { const b = document.querySelector('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]'); return Boolean(b?.disabled && (b.textContent || '').trim() === 'Pinged'); })()`, 'Ping lead settled in cooldown');
      const afterNudge = await ev<{ rows: number; label: string; disabled: boolean }>(`
        const b = document.querySelector('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]');
        return {
          rows: document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length,
          label: b?.textContent?.trim() || '',
          disabled: Boolean(b?.disabled),
        };
      `);
      assert.deepEqual(afterNudge, { rows: 3, label: 'Pinged', disabled: true });
      assert.equal(posts.filter((p) => p.path === '/api/tasks/task-owner-1/nudge').length, 1);

      // Successful Check for fix (kick_train): stays in place, settles to disabled Check queued.
      await clickSel('[data-item-id="blocked:lane:promote"] [data-action="primary"]');
      await waitFor(`(() => { const b = document.querySelector('[data-item-id="blocked:lane:promote"] [data-action="primary"]'); return Boolean(b?.disabled && (b.textContent || '').trim() === 'Check queued'); })()`, 'Check for fix settled in queued state');
      const afterKick = await ev<{ rows: number; label: string; disabled: boolean }>(`
        const b = document.querySelector('[data-item-id="blocked:lane:promote"] [data-action="primary"]');
        return {
          rows: document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length,
          label: b?.textContent?.trim() || '',
          disabled: Boolean(b?.disabled),
        };
      `);
      assert.deepEqual(afterKick, { rows: 3, label: 'Check queued', disabled: true });

      if (shotDir) {
        const cap443After = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'brief-443-after.png'), Buffer.from(String(cap443After['data'] ?? ''), 'base64'));
      }

      // Reload durability: reloading /?view=brief keeps both Pinged and Check queued disabled from server state.
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`(() => { const kb = document.querySelector('[data-item-id="blocked:lane:promote"] [data-action="primary"]'); return document.querySelectorAll('[data-widget="swarm.brief"] .sb-row').length === 3 && Boolean(kb?.disabled); })()`, '3 rows with server cooldowns after reload');
      const reloaded = await ev<{ nudgeLbl: string; nudgeDis: boolean; kickLbl: string; kickDis: boolean }>(`
        const nb = document.querySelector('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"]');
        const kb = document.querySelector('[data-item-id="blocked:lane:promote"] [data-action="primary"]');
        return {
          nudgeLbl: nb?.textContent?.trim() || '', nudgeDis: Boolean(nb?.disabled),
          kickLbl: kb?.textContent?.trim() || '', kickDis: Boolean(kb?.disabled),
        };
      `);
      assert.deepEqual(reloaded, { nudgeLbl: 'Pinged', nudgeDis: true, kickLbl: 'Check queued', kickDis: true });

      // RTL flip check on send icon.
      await ev(`document.documentElement.dir = 'rtl'; await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const rtlTransform = await ev<string>(`
        const svg = document.querySelector('[data-item-id="blocked:task:task-owner-1"] [data-action="primary"] imp-icon svg');
        return svg ? getComputedStyle(svg).transform : '';
      `);
      assert.equal(rtlTransform, 'matrix(-1, 0, 0, 1, 0, 0)', 'send icon flips horizontally in RTL');
      await ev(`document.documentElement.removeAttribute('dir');`);

      // Desktop 1440x900 split detail shows action_hint and meets >= 75% content height, 0px overflow.
      await setVp(1440, 900, false);
      await clickSel('[data-item-id="blocked:lane:promote"] button.imp-decision-card-main');
      await waitFor(`(() => {
        const det = document.querySelector('[data-widget="swarm.brief_detail"]');
        const body = det?.querySelector('[data-part="detail-body"]');
        const hint = det?.querySelector('[data-part="reply-hint"]');
        return new URLSearchParams(location.search).get('item') === 'blocked:lane:promote'
          && body?.hidden === false
          && Boolean((hint?.textContent || '').trim())
          && !det?.closest('imp-pane')?.hasAttribute('data-slide-state')
          && !det?.closest('[data-slide-state]');
      })()`, 'detail opened and settled on desktop');
      await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const desktopAudit = await ev<{ hintText: string; docOvX: number; contentRatio: number }>(`
        const scr = document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]');
        const hint = document.querySelector('[data-widget="swarm.brief_detail"] [data-part="reply-hint"]');
        return {
          hintText: hint?.textContent || '',
          docOvX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          contentRatio: scr.getBoundingClientRect().height / window.innerHeight,
        };
      `);
      assert.match(desktopAudit.hintText, /keeps this card open while checking/);
      assert.equal(desktopAudit.docOvX, 0, '0px horizontal overflow at 1440x900');
      assert.ok(desktopAudit.contentRatio >= 0.75, `desktop content ratio >= 0.75 (got ${desktopAudit.contentRatio})`);

      if (shotDir) {
        const cap1440 = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'brief-1440-detail.png'), Buffer.from(String(cap1440['data'] ?? ''), 'base64'));
      }

      // Resolving action (Retry / unpark_task) still removes row at 0 ms.
      await clickSel('[data-item-id="blocked:task:task-parked"] [data-action="primary"]');
      await waitFor(`!document.querySelector('[data-item-id="blocked:task:task-parked"]')`, 'resolving Retry removes parked row');
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      allowHttpErr = false;
      await ev(`document.documentElement.removeAttribute('dir');`).catch(() => {});
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('S3: renders full-context canonical <DecisionCard>, Clarifying Q&A preserving options, Answered strip + 15m SLA Ping lead, and unified Snooze (0 Hide)', async () => {
    errors.length = 0;
    const now = Date.now();
    const longA = 'Keep separate Brief and Flywheel decision queues with manual cross-sync';
    const longB = 'Collapse to one canonical Decision model across Brief, Inbox, and Tasks';
    let ver = 1;
    let status: 'open' | 'clarifying' | 'answered' = 'open';
    const clarifications: Array<Record<string, unknown>> = [];
    const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
    const mkSnap = (): Record<string, unknown> => ({
      ok: true,
      schema_version: 1,
      store_id: 'default',
      viewer_principal: 'human:owner',
      now_ms: Date.now(),
      head_seq: 900 + ver,
      plugins: { swarm: true, tasks: true, flywheel: true, diff: true, views: true, models: true },
      decide_count: status === 'answered' ? 0 : 1,
      decide_truncated: false,
      snoozed_count: 0,
      next_expiry_ms: null,
      decide: status === 'answered' ? [] : [{
        id: 'decision:inbox:inb-s3',
        kind: 'decision',
        source: 'inbox',
        revision: `r1:s3-${ver}`,
        priority: 1,
        blocks_count: 2,
        since_ms: now - 120_000,
        age_ms: 120_000,
        title: 'Choose canonical decision inbox',
        summary: 'Unify snooze across surfaces.',
        route: '/?view=tasks&task=t-s3',
        links: { task_id: 't-s3', inbox_id: 'inb-s3' },
        actions: [
          { id: 'option:0', label: longA, door: 'one_way', method: 'POST', path: '/api/inbox/inb-s3/respond', body: { action: 'decide', option_id: 'opt-a', expected_version: ver } },
          { id: 'option:1', label: longB, door: 'two_way', method: 'POST', path: '/api/inbox/inb-s3/respond', primary: true, body: { action: 'decide', option_id: 'opt-b', expected_version: ver } },
          { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: 'decision:inbox:inb-s3' } },
          { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: 'decision:inbox:inb-s3' } },
        ],
        detail: { inbox: { version: ver, requester: 'lead' } },
        decision: {
          decision_id: 'inb-s3',
          decision_status: status,
          headline: 'Choose how to unify the decision inbox',
          context: 'Two separate snooze stores let hidden items linger in Tasks and Inbox.',
          if_ignored: 'Queued UI slices stay blocked.',
          evidence: [
            { kind: 'diff', label: 'Diff #42', url: '/?view=diff&id=42' },
            { kind: 'error', label: 'Bad URL', url: 'javascript:alert(1)' },
          ],
          technical_details: 'field=snoozed_until_ms',
          options: [
            { id: 'opt-a', label: longA, summary: 'Keeps both.', tradeoff: 'Drift.', what_happens_next: 'Drops migration.', door: 'one_way' },
            { id: 'opt-b', label: longB, summary: 'One clock.', tradeoff: 'Retires local overlay.', what_happens_next: 'Shared snooze everywhere.', door: 'two_way' },
          ],
          recommended_option_id: 'opt-b',
          recommendation_rationale: 'Eliminates split-brain snooze state.',
          clarifications,
        },
      }],
      answered: [
        {
          id: 'inb-ans-fresh',
          decision_status: 'answered',
          headline: 'Fresh answer',
          chosen_option_id: 'opt-1',
          chosen_option_label: 'Ship option 1',
          answered_at_ms: now - 3 * 60_000,
          agent_waiting_sla_exceeded: false,
          route: '/?view=tasks&task=t-fresh',
          links: { task_id: 't-fresh' },
        },
        {
          id: 'inb-ans-stale',
          decision_status: 'answered',
          headline: 'Stale answer awaiting lead',
          answer_text: 'Run Tuesday morning',
          answered_at_ms: now - 20 * 60_000,
          agent_waiting_sla_exceeded: true,
          route: '/?view=tasks&task=t-stale',
          links: { task_id: 't-stale' },
        },
      ],
    });

    intercept = (rid, req) => {
      const u = new URL(req.url);
      if (req.method === 'GET' && u.pathname === '/api/brief') {
        fulfill(rid, 200, mkSnap(), [{ name: 'etag', value: `W/"s3-${ver}"` }]);
        return true;
      }
      if (req.method === 'POST') {
        const body = req.postData ? JSON.parse(req.postData) as Record<string, unknown> : {};
        posts.push({ path: u.pathname, body });
        if (u.pathname === '/api/inbox/inb-s3/respond') {
          ver++;
          if (body['action'] === 'start_discussion') {
            status = 'clarifying';
            clarifications.push({ id: 'q-1', question: String(body['message'] ?? ''), asked_by: 'human:owner', asked_at_ms: Date.now() });
          } else if (body['action'] === 'decide') {
            status = 'answered';
          }
          fulfill(rid, 200, { ok: true, decision_status: status });
          return true;
        }
        if (u.pathname === '/api/tasks/t-stale/nudge') {
          fulfill(rid, 200, { ok: true, nudged: true, cooldown_until_ms: Date.now() + 300_000 });
          return true;
        }
      }
      return false;
    };

    try {
      await setVp(1440, 900, false);
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`Boolean(document.querySelector('[data-item-id="decision:inbox:inb-s3"] [data-part="canonical-decision"]:not([hidden])'))`, 'canonical decision card mounted');

      const audit = await ev<{
        labels: string[]; btnLabels: string[]; recIds: string[]; dismissCount: number;
        hasAcceptDefault: boolean; badTag: string; answeredCount: number; slaCount: number;
        slaText: string; docOvX: number;
      }>(`
        const c = document.querySelector('[data-item-id="decision:inbox:inb-s3"] [data-part="canonical-decision"]');
        const strip = document.querySelector('[data-part="answered-strip"]');
        const slas = [...strip.querySelectorAll('[data-part="answered-sla"]')];
        const chips = [...c.querySelectorAll('[data-part="decision-evidence"] > *')];
        return {
          labels: [...c.querySelectorAll('[data-part="decision-option-label"]')].map((e) => e.textContent || ''),
          btnLabels: [...c.querySelectorAll('button[data-action="choose-option"] [data-part="decision-option-label"]')].map((e) => (e.textContent || '').trim()),
          recIds: [...c.querySelectorAll('[data-part="decision-option"][data-recommended="true"]')].map((e) => e.dataset.optionId || ''),
          dismissCount: document.querySelectorAll('[data-action="dismiss"]').length,
          hasAcceptDefault: (c.textContent || '').includes('Accept default'),
          badTag: chips[1]?.tagName || '',
          answeredCount: strip.querySelectorAll('[data-part="answered-item"]').length,
          slaCount: slas.length,
          slaText: slas[0]?.textContent?.trim() || '',
          docOvX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        };
      `);
      assert.deepEqual(audit.labels, [longA, longB]);
      assert.deepEqual(audit.btnLabels, [longA, longB]);
      assert.deepEqual(audit.recIds, ['opt-b']);
      assert.equal(audit.dismissCount, 0);
      assert.equal(audit.hasAcceptDefault, false);
      assert.equal(audit.badTag, 'SPAN');
      assert.equal(audit.answeredCount, 2);
      assert.equal(audit.slaCount, 1);
      assert.match(audit.slaText, /Still waiting on lead/);
      assert.equal(audit.docOvX, 0);

      // Unified Snooze menu presets on canonical card.
      await clickSel('[data-item-id="decision:inbox:inb-s3"] [data-part="canonical-decision"] [data-action="snooze"]');
      await waitFor(`document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'canonical snooze menu open');
      assert.deepEqual(
        await ev<string[]>(`return [...document.querySelectorAll('[data-part="brief-snooze-menu"] [role="menuitem"]')].map((e) => (e.textContent || '').trim());`),
        ['1h', '4h', 'Tomorrow 9 AM', '1 week'],
      );
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
      await waitFor(`!document.querySelector('[data-part="brief-snooze-menu"]')?.hasAttribute('open')`, 'canonical snooze menu closed');

      // Inline composer Send -> start_discussion with message -> navigate back -> Clarifying inline Q&A keeps both options intact.
      await ev(`
        const inp = document.querySelector('[data-item-id="decision:inbox:inb-s3"] [data-part="decision-note-input"]');
        inp.value = 'Does unsnooze restore Inbox too?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await clickSel('[data-item-id="decision:inbox:inb-s3"] [data-action="submit-other"]');
      await waitFor(`new URLSearchParams(location.search).get('view') === 'chat' || Boolean(new URLSearchParams(location.search).get('thread'))`, 'inline composer opened discussion thread');
      assert.equal(posts[0]?.path, '/api/inbox/inb-s3/respond');
      assert.equal(posts[0]?.body['action'], 'start_discussion');
      assert.equal(posts[0]?.body['message'], 'Does unsnooze restore Inbox too?');
      assert.equal(posts[0]?.body['expected_version'], 1);
      await cdp.send('Page.navigate', { url: `${fixProxy.url}/?view=brief` });
      await waitFor(`Boolean(document.querySelector('[data-item-id="decision:inbox:inb-s3"] [data-part="decision-clarifying-banner"]'))`, 'clarifying banner visible');
      assert.equal(await ev<number>(`return document.querySelectorAll('[data-item-id="decision:inbox:inb-s3"] [data-part="decision-option"]').length;`), 2, 'options preserved while clarifying');

      // Ping lead on stale answered row -> POST /api/tasks/t-stale/nudge -> Pinged.
      await clickSel('[data-part="answered-strip"] [data-action="ping-lead"]');
      await waitFor(`(document.querySelector('[data-part="answered-strip"] [data-action="ping-lead"]')?.textContent || '').trim() === 'Pinged'`, 'Ping lead settled to Pinged');
      assert.equal(posts.some((p) => p.path === '/api/tasks/t-stale/nudge'), true);

      // Choose recommended option with optional note -> action="decide".
      await ev(`
        const inp = document.querySelector('[data-item-id="decision:inbox:inb-s3"] [data-part="canonical-decision"] input');
        inp.value = 'Looks clean';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await clickSel('[data-item-id="decision:inbox:inb-s3"] [data-action="choose-option"][data-option-id="opt-b"]');
      await waitFor(`!document.querySelector('[data-item-id="decision:inbox:inb-s3"]')`, 'chosen decision resolved from Brief');
      assert.deepEqual(posts.at(-1), {
        path: '/api/inbox/inb-s3/respond',
        body: { action: 'decide', option_id: 'opt-b', note: 'Looks clean', expected_version: 2 },
      });
      assert.deepEqual(errors, []);
    } finally {
      intercept = null;
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('9. S4b: delegates non-decision task items to canonical Tasks WorkDrawer and fails closed when Tasks is disabled', async () => {
    errors.length = 0;
    const tasksOffSrv = await startServer('[plugins.tasks]\nenabled = false');
    const seedBlocked = (base: string) => dsSeedTask(base, {
      id: 't-s4b-9',
      title: 'Blocked migration task',
      status: 'blocked',
      priority: 1,
      channel: 'main',
      created_by: 'human:owner',
      blocked_kind: 'owner',
      blocked_reason: 'Held on upstream tag.',
    });
    try {
      await Promise.all([seedBlocked(tasksOffSrv.baseUrl), seedBlocked(srv.baseUrl)]);
      await setVp(1440, 900, false);
      // Tasks disabled: fail closed with state card, zero duplicate task <dl>, zero redirect.
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${tasksOffSrv.baseUrl}/?view=brief&item=blocked:task:t-s4b-9` });
      await waitFor(`(document.querySelector('[data-widget="swarm.brief_detail"] imp-state-card')?.textContent || '').includes('Tasks unavailable.')`, 'fail-closed state card');
      assert.equal(await ev<number>(`return document.querySelectorAll('[data-widget="swarm.brief_detail"] .sb-dl dt').length;`), 0);
      assert.equal(await ev<string>(`return new URLSearchParams(location.search).get('view') || '';`), 'brief');

      // Tasks enabled: delegates directly to /?view=tasks&task=t-s4b-9.
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=brief&item=blocked:task:t-s4b-9` });
      await waitFor(`(() => { const sp = new URLSearchParams(location.search); return sp.get('view') === 'tasks' && sp.get('task') === 't-s4b-9'; })()`, 'delegated to Tasks WorkDrawer');
      assert.deepEqual(errors, []);
    } finally {
      await tasksOffSrv.stop();
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('task-7493: direct-store Brief defaults to Chat-only Needs you + Active, persists Sources toggles across reload, and clears Needs you bidirectionally with Chat', async () => {
    errors.length = 0;
    const now = Date.now();
    const nodes = new Map<string, Record<string, unknown>>([
      ['task-101', { id: 'task-101', owner: 'human:owner', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Choose rollout window for v2 auth', status: 'in_progress', priority: 1, created_by: 'human:owner', origin_message_id: 'msg-101', thread_id: 'msg-101', channel: 'main', updated_at_ms: now - 12 * 60_000 }, version: 2, updated_at: now - 12 * 60_000 }],
      ['inb-101', { id: 'inb-101', owner: 'agent:lead', tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:owner'], body: { inbox_kind: 'decision_request', status: 'pending', decision_status: 'open', requested_by: 'agent:lead', task_id: 'task-101', thread_id: 'msg-101', channel: 'main', priority: 1, created_at: now - 12 * 60_000, metadata: { message_id: 'msg-101' }, decision_packet: { headline: 'Choose rollout window for v2 auth', context: 'Canary passed 48h soak.', options: [{ id: 'morning', label: 'Tomorrow 9 AM', summary: 'Low traffic.', door: 'two_way' }], recommended_option_id: 'morning' } }, version: 3, updated_at: now - 12 * 60_000 }],
      ['msg-101', { id: 'msg-101', owner: 'agent:lead', tags: ['message', 'waiting:human:owner', 'attention:human:owner', 'channel:main'], body: { body: 'Choose rollout window for v2 auth?', decision_id: 'inb-101', channel: 'main', created_at: now - 12 * 60_000 }, version: 2, updated_at: now - 12 * 60_000 }],
      ['task-102', { id: 'task-102', owner: 'human:owner', tags: ['task', 'status:in_progress', 'waiting:human:owner', 'channel:main'], body: { title: 'Confirm export format', description: 'UTC or local?', status: 'in_progress', priority: 2, created_by: 'human:owner', thread_id: 'msg-102', channel: 'main', updated_at_ms: now - 30 * 60_000 }, version: 1, updated_at: now - 30 * 60_000 }],
      ['msg-102', { id: 'msg-102', owner: 'agent:lead', tags: ['message', 'channel:main'], body: { body: 'Confirm export format: UTC or local?', channel: 'main', created_at: now - 30 * 60_000 }, version: 1, updated_at: now - 30 * 60_000 }],
      ['task-104', { id: 'task-104', owner: 'agent:worker-1', tags: ['task', 'status:in_progress', 'channel:main'], body: { title: 'Tighten offline sync retry backoff', active_form: 'Running reconnect stress suite', status: 'in_progress', priority: 1, created_by: 'human:owner', thread_id: 'msg-104', channel: 'main', updated_at_ms: now - 4 * 60_000 }, version: 4, updated_at: now - 4 * 60_000 }],
      ['task-slack-1', { id: 'task-slack-1', owner: 'human:owner', tags: ['task', 'status:blocked', 'source:slack', 'channel:ops'], body: { title: 'Slack: Reply to #infra ping', status: 'blocked', source: 'slack', blocked_reason: 'External thread', created_by: 'human:owner', thread_id: 'sl-1', channel: 'ops', updated_at_ms: now - 8 * 60_000 }, version: 1, updated_at: now - 8 * 60_000 }],
      ['flywheel_binding:b-9', { id: 'flywheel_binding:b-9', owner: 'agent:flywheel', tags: ['flywheel_binding', 'triage:pending'], body: { title: 'Triage flaky CI suite #42', status: 'pending', source: 'flywheel', priority: 2, updated_at_ms: now - 25 * 60_000 }, version: 1, updated_at: now - 25 * 60_000 }],
    ]);
    let seq = 10;
    const commits: Array<Record<string, unknown>> = [];
    const applyOps = (ops: Array<Record<string, unknown>>): void => {
      for (const op of ops) {
        const put = op['PutNode'] as { id: string; tags?: string[]; body?: Record<string, unknown>; owner?: string } | undefined;
        if (put) {
          const cur = nodes.get(put.id);
          nodes.set(put.id, { ...cur, id: put.id, owner: put.owner ?? cur?.['owner'], tags: put.tags ?? cur?.['tags'] ?? [], body: put.body ?? cur?.['body'] ?? {}, version: Number(cur?.['version'] ?? 0) + 1, updated_at: now });
        }
        const patch = op['PatchNode'] as { id: string; patch: Record<string, unknown> } | undefined;
        if (patch && nodes.has(patch.id)) {
          const cur = nodes.get(patch.id)!;
          nodes.set(patch.id, { ...cur, body: { ...(cur['body'] as Record<string, unknown>), ...patch.patch }, version: Number(cur['version']) + 1 });
        }
        const rm = op['RemoveTags'] as { id: string; tags: string[] } | undefined;
        if (rm && nodes.has(rm.id)) {
          const cur = nodes.get(rm.id)!;
          nodes.set(rm.id, { ...cur, tags: (cur['tags'] as string[]).filter((t) => !rm.tags.includes(t)), version: Number(cur['version']) + 1 });
        }
        const add = op['AddTags'] as { id: string; tags: string[] } | undefined;
        if (add && nodes.has(add.id)) {
          const cur = nodes.get(add.id)!;
          nodes.set(add.id, { ...cur, tags: [...new Set([...(cur['tags'] as string[]), ...add.tags])], version: Number(cur['version']) + 1 });
        }
      }
    };
    const fwOffSrv = await startServer('[plugins.flywheel]\nenabled = false');
    const added = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `
        const sym = Symbol.for('imp.briefSources.v1');
        const map = globalThis[sym] || (globalThis[sym] = new Map());
        map.set('slack', { label: 'Slack', description: 'Mentions bridged from Slack', enabled: true });
        map.set('github', { label: 'GitHub', description: 'Assigned PR reviews', enabled: false });
      `,
    });
    intercept = (rid, req) => {
      if (!req.url.startsWith(fwOffSrv.baseUrl) || req.method !== 'POST') return false;
      const u = new URL(req.url);
      let body: Record<string, unknown> = {};
      try { body = JSON.parse(req.postData || '{}') as Record<string, unknown>; } catch { return false; }
      const hdrs = [{ name: 'x-imp-store-seq', value: String(seq) }];
      if (u.pathname.endsWith('/api/v1/query')) {
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        const tag = String(q['tag'] ?? '');
        if (tag === 'task' || tag === 'inbox' || tag === 'triage:pending' || tag === 'message') {
          const reqTags = Array.isArray(q['require_tags']) ? q['require_tags'] as string[] : [];
          const items = [...nodes.values()]
            .filter((n) => { const ts = n['tags'] as string[]; return ts.includes(tag) && reqTags.every((rt) => ts.includes(rt)); })
            .map((node) => ({ node, out_edges: [] }));
          fulfill(rid, 200, { result: { items, exhausted: true } }, hdrs);
          return true;
        }
      }
      if (u.pathname.endsWith('/api/v1/read')) {
        const rd = (body['read'] ?? {}) as Record<string, unknown>;
        const nid = (rd['Node'] as { id?: string } | undefined)?.id;
        if (nid && nodes.has(nid)) { fulfill(rid, 200, { result: { Node: nodes.get(nid) } }, hdrs); return true; }
        if (rd['Snapshot']) {
          const reads = (rd['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
          if (reads.some((r) => nodes.has(String((r['Node'] as { id?: string } | undefined)?.id ?? '')))) {
            const results = reads.map((r) => r['Node'] ? { Node: nodes.get((r['Node'] as { id: string }).id) ?? null } : { Edges: [] });
            fulfill(rid, 200, { result: { Snapshot: { results } } }, hdrs);
            return true;
          }
        }
      }
      if (u.pathname.endsWith('/api/v1/commit')) {
        const ops = (body['ops'] ?? []) as Array<Record<string, unknown>>;
        const touches = JSON.stringify(ops);
        if (touches.includes('inb-101') || touches.includes('msg-101') || touches.includes('task-102')) {
          commits.push(body);
          applyOps(ops);
          seq += 1;
          fulfill(rid, 200, { ok: true, head_seq: seq }, [{ name: 'x-imp-store-seq', value: String(seq) }]);
          return true;
        }
      }
      return false;
    };
    try {
      await setVp(1440, 900, false);
      await cdp.send('Storage.clearDataForOrigin', { origin: fwOffSrv.baseUrl, storageTypes: 'all' }).catch(() => {});
      await cdp.send('Page.navigate', { url: `${fwOffSrv.baseUrl}/?view=brief` });
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (2)' && document.querySelector('[data-part="active-section"]')?.title === 'Active (1)'`, 'default Needs you (2) + Active (1)');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="brief-summary"]')?.textContent || '';`), '2 need you \u00b7 1 active');
      assert.equal(await ev<boolean>(`return (document.querySelector('[data-widget="swarm.brief"]')?.textContent || '').includes('Slack: Reply');`), false, 'exogenous Slack excluded by default');
      assert.equal(await ev<boolean>(`return (document.querySelector('[data-widget="swarm.brief"]')?.textContent || '').includes('Triage flaky CI');`), false, 'Flywheel excluded by default');

      // 0px horizontal overflow at 1440x900 & 390x844 (Light + Dark) and Sources popover lists Chat ON, Slack/GitHub OFF, no Flywheel.
      for (const [w, h, mob] of [[390, 844, true], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        for (const scheme of ['light', 'dark'] as const) {
          const ov = await ev<{ doc: number; scr: number }>(`
            document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const scr = document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]');
            return { doc: document.documentElement.scrollWidth - document.documentElement.clientWidth, scr: scr.scrollWidth - scr.clientWidth };
          `);
          assert.deepEqual(ov, { doc: 0, scr: 0 }, `${w}x${h} ${scheme}: 0px overflow`);
        }
      }
      await clickSel('[data-action="brief-sources"]');
      await waitFor(`document.querySelector('[data-part="brief-sources-popover"]')?.hasAttribute('open')`, 'Sources popover open');
      const srcRows = await ev<Array<[string, string]>>(`
        return [...document.querySelectorAll('[data-part="brief-sources-popover"] [data-source-id]')].map((r) => [r.dataset.sourceId, r.dataset.enabled]);
      `);
      assert.deepEqual(srcRows, [['chat_tasks', 'true'], ['slack', 'false'], ['github', 'false']]);

      // Toggle Slack ON -> live merge without reload, persists across Page.reload!
      await ev(`window.__t7493NoReload = 1;`);
      await clickSel('[data-source-toggle="slack"]');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (3)' && (document.querySelector('[data-widget="swarm.brief"]')?.textContent || '').includes('Slack: Reply')`, 'Slack merged live');
      assert.equal(await ev<number>(`return window.__t7493NoReload;`), 1, 'updated without reload');

      await cdp.send('Page.reload');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (3)' && (document.querySelector('[data-widget="swarm.brief"]')?.textContent || '').includes('Slack: Reply')`, 'Slack persisted across reload');

      // Toggle Slack OFF, then Chat OFF -> all-sources-off zero state; toggle Chat back ON.
      await clickSel('[data-action="brief-sources"]');
      await waitFor(`document.querySelector('[data-part="brief-sources-popover"]')?.hasAttribute('open')`, 'Sources reopen');
      await clickSel('[data-source-toggle="slack"]');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (2)'`, 'Slack removed live');
      await clickSel('[data-source-toggle="chat_tasks"]');
      await waitFor(`document.querySelector('[data-part="zero-state"]')?.hidden === false && (document.querySelector('[data-part="zero-state"]')?.description || '').includes('All sources are off')`, 'all sources off empty state');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="zero-state"]')?.title || '';`), 'Nothing needs you');
      await clickSel('[data-source-toggle="chat_tasks"]');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.hidden === false && document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (2)' && Boolean(document.querySelector('[data-widget="swarm.brief"] [data-option-id="morning"]'))`, 'Chat restored');
      await ev(`document.querySelector('[data-part="brief-sources-popover"]')?.hide?.();`);

      // Answer canonical decision in Brief -> clears Brief AND atomically clears waiting:human:owner on linked Chat msg-101.
      await clickSel('[data-widget="swarm.brief"] button[data-action="choose-option"][data-option-id="morning"]');
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.title === 'Needs you (1)'`, 'Brief dropped answered decision');
      for (let i = 0; i < 60 && commits.length === 0; i++) await sleep(30);
      assert.equal((nodes.get('msg-101')!['tags'] as string[]).includes('waiting:human:owner'), false, 'linked Chat msg-101 wait cleared atomically');

      // Clicking an Active row jumps straight to its originating Chat thread.
      await clickSel('[data-part="active-section"] .sb-act-row[data-task-id="task-104"] .sb-act-title');
      await waitFor(`(() => { const sp = new URLSearchParams(location.search); return (sp.get('view') === 'chat' || window.__impWorkbench?.view?.peek?.() === 'chat') && sp.get('thread') === 'msg-104'; })()`, 'Active row navigated to Chat thread');

      // Chat -> Brief: open Chat filtered to Needs you, confirm msg-101 is gone and task-102 shows unified Needs you pill,
      // clear it from Chat, and verify Brief drops to 0 Needs you with all 3 tasks in Active.
      await cdp.send('Page.navigate', { url: `${fwOffSrv.baseUrl}/?view=chat&channel=main&filter=waiting` });
      await waitFor(`document.querySelector('.swarm-wait-label')?.textContent === 'Needs you'`, 'Chat displays unified Needs you pill for task-102');
      assert.equal(await ev<number>(`return document.querySelectorAll('.swarm-wait-pill').length;`), 1, 'only task-102 remains waiting in Chat (msg-101 cleared)');
      await clickSel('.swarm-wait-clear');
      for (let i = 0; i < 60 && (nodes.get('task-102')!['tags'] as string[]).includes('waiting:human:owner'); i++) await sleep(30);
      assert.equal((nodes.get('task-102')!['tags'] as string[]).includes('waiting:human:owner'), false, 'Chat cleared task-102 wait');
      await waitFor(`(document.body.textContent || '').includes('Nothing needs you in this channel.')`, 'Chat shows Nothing needs you empty state');
      await cdp.send('Page.navigate', { url: `${fwOffSrv.baseUrl}/?view=brief` });
      await waitFor(`document.querySelector('[data-part="waiting-section"]')?.hidden === true && document.querySelector('[data-part="active-section"]')?.title === 'Active (3)'`, 'Brief Needs you cleared & all 3 tasks in Active');
    } finally {
      intercept = null;
      if (typeof added['identifier'] === 'string') {
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: added['identifier'] }).catch(() => {});
      }
      await fwOffSrv.stop();
      await setVp(1440, 900, false).catch(() => {});
    }
  });

  it('task-7502: direct-store Brief <imp-decision-card> supports Something else…, Discuss -> new Chat thread (idempotent + 409 race), resolve-after-Discuss, and legacy 0-option fallback', async () => {
    errors.length = 0;
    const shotDir = process.env['BRIEF_CDP_SHOT_DIR']?.trim() || '';
    const maybeShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(String(res['data']), 'base64'));
    };
    const now = Date.now();
    const tid = 'msg-discuss-74824fa6f4f4e512';
    const legTid = 'msg-discuss-4b8cf1e4032545b0';
    const nodes = new Map<string, Record<string, unknown>>([
      ['task-42', {
        id: 'task-42', owner: 'human:owner',
        tags: ['task', 'status:in_progress', 'channel:main'],
        body: { title: 'Roll out v2 auth', status: 'in_progress', priority: 1, created_by: 'human:owner', origin_message_id: 'msg-origin-42', thread_id: 'msg-origin-42', channel: 'main', updated_at_ms: now - 10 * 60_000 },
        version: 2, updated_at: now - 10 * 60_000,
      }],
      ['task-leg-1', {
        id: 'task-leg-1', owner: 'human:owner',
        tags: ['task', 'status:in_progress', 'channel:main'],
        body: { title: 'Set archive retention policy', status: 'in_progress', priority: 2, created_by: 'human:owner', origin_message_id: 'msg-origin-leg', thread_id: 'msg-origin-leg', channel: 'main', updated_at_ms: now - 20 * 60_000 },
        version: 1, updated_at: now - 20 * 60_000,
      }],
      ['inb-dec-42', {
        id: 'inb-dec-42', owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'decision:v1', 'waiting:human:owner', 'channel:main'],
        body: {
          inbox_kind: 'decision_request', status: 'pending', decision_status: 'open',
          requested_by: 'agent:lead', task_id: 'task-42', thread_id: 'msg-origin-42', channel: 'main', priority: 1,
          created_at: now - 10 * 60_000,
          decision_packet: {
            headline: 'Choose rollout window for v2 auth',
            context: 'Canary passed a 48h soak with zero regressions across 3 regions.',
            options: [
              { id: 'morning', label: 'Tomorrow 9 AM', summary: 'Lowest traffic window with full on-call.', tradeoff: 'Short notice for partner teams.', door: 'two_way' },
              { id: 'monday', label: 'Monday 10 AM', summary: 'Gives partners 2 extra days to verify.', door: 'two_way' },
              { id: 'hold', label: 'Hold for next release', summary: 'Wait for batch audit report.', door: 'two_way' },
            ],
            recommended_option_id: 'morning',
          },
        },
        version: 2, updated_at: now - 10 * 60_000,
      }],
      ['inbox_decision_legacy_1', {
        id: 'inbox_decision_legacy_1', owner: 'agent:lead',
        tags: ['inbox', 'status:pending', 'waiting:human:owner', 'channel:main'],
        body: {
          inbox_kind: 'decision_request', status: 'pending',
          requested_by: 'agent:lead', task_id: 'task-leg-1', channel: 'main', priority: 2,
          created_at: now - 20 * 60_000,
          title: 'Preferred archive retention window?',
          context: 'No preset options yet — pick a custom window or open a thread.',
          options: [],
        },
        version: 1, updated_at: now - 20 * 60_000,
      }],
    ]);
    let seq = 20;
    let simulateRaceOnLegacy = false;
    const commits: Array<Record<string, unknown>> = [];
    const applyOps = (ops: Array<Record<string, unknown>>): void => {
      for (const op of ops) {
        const put = op['PutNode'] as { id: string; tags?: string[]; body?: Record<string, unknown>; owner?: string } | undefined;
        if (put) {
          const cur = nodes.get(put.id);
          nodes.set(put.id, { ...cur, id: put.id, owner: put.owner ?? cur?.['owner'], tags: put.tags ?? cur?.['tags'] ?? [], body: put.body ?? cur?.['body'] ?? {}, version: Number(cur?.['version'] ?? 0) + 1, updated_at: now + seq });
        }
      }
    };
    const decSrv = await startServer('[plugins.flywheel]\nenabled = false');
    intercept = (rid, req) => {
      if (!req.url.startsWith(decSrv.baseUrl) || req.method !== 'POST') return false;
      const u = new URL(req.url);
      let body: Record<string, unknown> = {};
      try { body = JSON.parse(req.postData || '{}') as Record<string, unknown>; } catch { return false; }
      const hdrs = [{ name: 'x-imp-store-seq', value: String(seq) }];
      if (u.pathname.endsWith('/api/v1/query')) {
        const q = (body['query'] ?? {}) as Record<string, unknown>;
        const tag = String(q['tag'] ?? '');
        if (tag === 'task' || tag === 'inbox' || tag === 'triage:pending' || tag === 'message') {
          const reqTags = Array.isArray(q['require_tags']) ? q['require_tags'] as string[] : [];
          const items = [...nodes.values()]
            .filter((n) => { const ts = n['tags'] as string[]; return ts.includes(tag) && reqTags.every((rt) => ts.includes(rt)); })
            .map((node) => ({ node, out_edges: [] }));
          fulfill(rid, 200, { result: { items, exhausted: true } }, hdrs);
          return true;
        }
      }
      if (u.pathname.endsWith('/api/v1/read')) {
        const rd = (body['read'] ?? {}) as Record<string, unknown>;
        const nid = (rd['Node'] as { id?: string } | undefined)?.id;
        if (nid && nodes.has(nid)) { fulfill(rid, 200, { result: { Node: nodes.get(nid) } }, hdrs); return true; }
        if (rd['Snapshot']) {
          const reads = (rd['Snapshot'] as { reads: Array<Record<string, unknown>> }).reads;
          if (reads.some((r) => nodes.has(String((r['Node'] as { id?: string } | undefined)?.id ?? '')))) {
            const results = reads.map((r) => r['Node'] ? { Node: nodes.get((r['Node'] as { id: string }).id) ?? null } : { Edges: [] });
            fulfill(rid, 200, { result: { Snapshot: { results } } }, hdrs);
            return true;
          }
        }
      }
      if (u.pathname.endsWith('/api/v1/commit')) {
        const ops = (body['ops'] ?? []) as Array<Record<string, unknown>>;
        const touches = JSON.stringify(ops);
        if (touches.includes('inb-dec-42') || touches.includes('inbox_decision_legacy_1')) {
          if (simulateRaceOnLegacy && touches.includes(legTid)) {
            // Simulate a concurrent winner committing the deterministic thread first -> 409 triggers re-read idempotency.
            simulateRaceOnLegacy = false;
            applyOps(ops);
            seq += 1;
            fulfill(rid, 409, { ok: false, code: 'E_CONFLICT', error: 'version conflict' }, [{ name: 'x-imp-store-seq', value: String(seq) }]);
            return true;
          }
          commits.push(body);
          applyOps(ops);
          seq += 1;
          fulfill(rid, 200, { ok: true, head_seq: seq }, [{ name: 'x-imp-store-seq', value: String(seq) }]);
          return true;
        }
      }
      return false;
    };
    const setScheme = async (scheme: 'light' | 'dark'): Promise<void> => {
      await ev(`
        document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
    };
    try {
      await setVp(1440, 900, false);
      await cdp.send('Storage.clearDataForOrigin', { origin: decSrv.baseUrl, storageTypes: 'all' }).catch(() => {});
      await cdp.send('Page.navigate', { url: `${decSrv.baseUrl}/?view=brief` });
      await waitFor(`document.querySelectorAll('[data-widget="swarm.brief"] imp-decision-card[data-canonical="true"]').length === 2`, 'both canonical & legacy 0-option decision cards mounted');

      const cardSel = '[data-widget="swarm.brief"] [data-item-id="decision:inbox:inb-dec-42"]';
      await waitFor(`Boolean(document.querySelector('${cardSel} [data-part="mic"]'))`, 'shared speech2text mic attached to decision card composer');

      // Shared mic + send icon parity with Omnibox; zero radio buttons or separate footer buttons.
      const parity = await ev<{
        omMic: string | null; omSend: string | null; dcMic: string | null; dcSend: string | null;
        radios: number; legacyBtns: number; sendDisabled: boolean;
      }>(`
        const om = document.querySelector('imp-omnibox');
        const c = document.querySelector('${cardSel}');
        return {
          omMic: om?.querySelector('[data-part="mic"] imp-icon')?.getAttribute('name') ?? null,
          omSend: om?.querySelector('[data-part="send"] imp-icon')?.getAttribute('name') ?? null,
          dcMic: c?.querySelector('[data-part="mic"] imp-icon')?.getAttribute('name') ?? null,
          dcSend: c?.querySelector('[data-part="send"] imp-icon')?.getAttribute('name') ?? null,
          radios: c.querySelectorAll('[role="radio"], [role="radiogroup"]').length,
          legacyBtns: c.querySelectorAll('[data-action="other-direction"], [data-action="discuss"], [data-action="ask-question"], [data-part="decision-compose-actions"]').length,
          sendDisabled: Boolean(c.querySelector('[data-part="send"]')?.disabled),
        };
      `);
      assert.equal(parity.dcMic, parity.omMic);
      assert.equal(parity.dcSend, parity.omSend);
      assert.equal(parity.dcMic, 'mic');
      assert.equal(parity.dcSend, 'arrow-up');
      assert.equal(parity.radios, 0);
      assert.equal(parity.legacyBtns, 0);
      assert.equal(parity.sendDisabled, true);

      // 0px horizontal overflow across 375x812, 390x844, 443x862, 851x785, 1440x900 (Light + Dark) + open screenshots.
      for (const [w, h, mob] of [[375, 812, true], [390, 844, true], [443, 862, true], [851, 785, false], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        for (const scheme of ['light', 'dark'] as const) {
          await setScheme(scheme);
          const ov = await ev<{ doc: number; scr: number }>(`
            const scr = document.querySelector('[data-widget="swarm.brief"] [data-part="scroll"]');
            return { doc: document.documentElement.scrollWidth - document.documentElement.clientWidth, scr: scr.scrollWidth - scr.clientWidth };
          `);
          assert.deepEqual(ov, { doc: 0, scr: 0 }, `brief decision ${w}x${h} ${scheme}: 0px overflow`);
          if (w === 1440 || w === 390) await maybeShot(`brief-open-${w}-${scheme}`);
        }
        if (w === 375 || w === 390) {
          const fit = await ev<{
            cardH: number; textW: number; availW: number; sameRow: boolean;
            small: Array<{ id: string; w: number; h: number }>;
            overlaps: string[];
          }>(`
            const c = document.querySelector('${cardSel}');
            const inp = c.querySelector('[data-part="decision-note-input"]');
            const cs = getComputedStyle(inp);
            const cv = document.createElement('canvas').getContext('2d');
            cv.font = cs.font;
            const availW = inp.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
            const mic = c.querySelector('[data-part="mic"]').getBoundingClientRect();
            const send = c.querySelector('[data-part="send"]').getBoundingClientRect();
            const ir = inp.getBoundingClientRect();
            const sameRow = Math.abs(ir.top - mic.top) <= 1 && Math.abs(mic.top - send.top) <= 1;
            const ctrls = [...c.querySelectorAll('button, imp-button, input')]
              .filter((el) => { const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; });
            const small = [];
            const overlaps = [];
            const tag = (el) => el.dataset.action || el.dataset.part || el.className;
            for (let i = 0; i < ctrls.length; i++) {
              const a = ctrls[i].getBoundingClientRect();
              if (a.width < 44 || a.height < 44) small.push({ id: tag(ctrls[i]), w: Math.round(a.width), h: Math.round(a.height) });
              for (let j = i + 1; j < ctrls.length; j++) {
                if (ctrls[i].contains(ctrls[j]) || ctrls[j].contains(ctrls[i])) continue;
                const b = ctrls[j].getBoundingClientRect();
                const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
                const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
                if (ox > 0.5 && oy > 0.5) overlaps.push(tag(ctrls[i]) + ' x ' + tag(ctrls[j]));
              }
            }
            return {
              cardH: Math.round(c.getBoundingClientRect().height * 10) / 10,
              textW: Math.ceil(cv.measureText(inp.placeholder).width),
              availW: Math.floor(availW),
              sameRow, small, overlaps,
            };
          `);
          assert.ok(fit.textW <= fit.availW, `${w}px placeholder truncated: ${fit.textW}px > ${fit.availW}px`);
          assert.equal(fit.sameRow, true, `${w}px input, mic, and send share one row`);
          assert.deepEqual(fit.small, [], `${w}px all visible decision controls >= 44x44px`);
          assert.deepEqual(fit.overlaps, [], `${w}px zero overlapping decision controls`);
          if (w === 390) assert.ok(fit.cardH <= 320, `390px open card must stay compact (<= 320px), got ${fit.cardH}px`);
        }
      }

      // Blank Enter triggers inline validation; Escape clears error & blurs without committing.
      await setVp(390, 844, true);
      await ev(`document.querySelector('${cardSel} [data-part="decision-note-input"]')?.focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter' });
      await waitFor(`document.querySelector('${cardSel} [data-part="decision-other-error"]')?.hidden === false`, 'blank inline error shown');
      assert.equal(commits.length, 0, 'blank submit must not commit');
      await setScheme('dark');
      await maybeShot('brief-error-390-dark');
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
      await waitFor(`document.querySelector('${cardSel} [data-part="decision-other-error"]')?.hidden === true && document.activeElement !== document.querySelector('${cardSel} [data-part="decision-note-input"]')`, 'Escape clears error and blurs composer');

      // Typed draft arms data-ready Send button (capture 1440 & 390, Light & Dark), then Send spawns seeded Chat thread.
      await ev(`
        const inp = document.querySelector('${cardSel} [data-part="decision-note-input"]');
        inp.focus();
        inp.value = 'Can we do Tuesday 9 AM instead?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await waitFor(`document.querySelector('${cardSel} [data-part="send"]')?.hasAttribute('data-ready') === true`, 'send button armed');
      for (const [w, h, mob] of [[1440, 900, false], [390, 844, true]] as const) {
        await setVp(w, h, mob);
        for (const scheme of ['light', 'dark'] as const) {
          await setScheme(scheme);
          await maybeShot(`brief-other-${w}-${scheme}`);
        }
      }
      await setVp(1440, 900, false);
      await clickSel(`${cardSel} [data-action="submit-other"]`);
      await waitFor(`new URLSearchParams(location.search).get('thread') === ${JSON.stringify(tid)}`, 'Send navigated to new Chat thread');
      assert.equal(commits.length, 1);
      const msg = nodes.get(tid)!;
      assert.ok(msg, 'deterministic root message created');
      const msgBody = msg['body'] as Record<string, unknown>;
      assert.ok(String(msgBody['body']).includes('**Decision:** Choose rollout window for v2 auth'));
      assert.ok(String(msgBody['body']).includes('**Reply:** Can we do Tuesday 9 AM instead?'));
      for (const k of ['decision_id', 'discussion_for_decision_id', 'work_id', 'task_id', 'reply_to']) {
        assert.equal(k in msgBody, false, `seeded thread omits ${k}`);
      }
      assert.equal((nodes.get('inb-dec-42')!['body'] as Record<string, unknown>)['thread_id'], 'msg-origin-42');

      // Return to Brief -> Discussing banner + Open thread → + options still live; capture screenshots.
      await cdp.send('Page.navigate', { url: `${decSrv.baseUrl}/?view=brief` });
      await waitFor(`Boolean(document.querySelector('${cardSel} [data-part="decision-discussing-banner"]'))`, 'Discussing banner rendered');
      assert.equal(await ev<string>(`return (document.querySelector('${cardSel} [data-action="open-discussion-thread"]')?.textContent || '').trim();`), 'Open thread \u2192');
      assert.equal(await ev<string>(`return document.querySelector('${cardSel} [data-part="decision-composer"]')?.dataset.mode || '';`), 'other');
      for (const [w, h, mob] of [[1440, 900, false], [390, 844, true]] as const) {
        await setVp(w, h, mob);
        if (w === 390) {
          const thRect = await ev<{ w: number; h: number }>(`
            const r = document.querySelector('${cardSel} [data-action="open-discussion-thread"]').getBoundingClientRect();
            return { w: Math.round(r.width), h: Math.round(r.height) };
          `);
          assert.ok(thRect.w >= 44 && thRect.h >= 44, `Open thread → hit target < 44px: ${JSON.stringify(thRect)}`);
        }
        for (const scheme of ['light', 'dark'] as const) {
          await setScheme(scheme);
          await maybeShot(`brief-discussing-${w}-${scheme}`);
        }
      }

      // 1-click resolve after Discuss preserves discussion_thread_id.
      await setVp(1440, 900, false);
      await clickSel(`${cardSel} button[data-action="choose-option"][data-option-id="morning"]`);
      await waitFor(`!document.querySelector('${cardSel}')`, 'discussing decision resolved');
      for (let i = 0; i < 60 && commits.length < 2; i++) await sleep(30);
      assert.equal((nodes.get('inb-dec-42')!['body'] as Record<string, unknown>)['discussion_thread_id'], tid);

      // Legacy 0-option card: no empty options box; inline Send under simulated 409 race idempotently opens the single thread!
      const legSel = '[data-widget="swarm.brief"] [data-item-id="decision:inbox:inbox_decision_legacy_1"]';
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('${legSel} [data-part="decision-options"]'));`), false);
      simulateRaceOnLegacy = true;
      await ev(`
        const inp = document.querySelector('${legSel} [data-part="decision-note-input"]');
        inp.value = 'What about 90 days?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await clickSel(`${legSel} [data-action="submit-other"]`);
      await waitFor(`new URLSearchParams(location.search).get('thread') === ${JSON.stringify(legTid)}`, '409 race idempotently navigated to legacy discussion thread');
      assert.equal([...nodes.values()].filter((n) => (n['tags'] as string[]).includes('message')).length, 2);
      assert.equal(errors.filter((e) => e.startsWith('http 409:') && e.endsWith('/api/v1/commit')).length, 1, 'expected simulated 409 race');
      assert.deepEqual(errors.filter((e) => !(e.startsWith('http 409:') && e.endsWith('/api/v1/commit'))), []);
    } finally {
      intercept = null;
      await decSrv.stop();
      await setVp(1440, 900, false).catch(() => {});
    }
  });
});
