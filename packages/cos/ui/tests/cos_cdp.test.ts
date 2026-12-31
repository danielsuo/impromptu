// Fail-closed headless Chrome CDP suite for packages/cos/ui (5-band CoS Cockpit,
// shared Listening pill, Scope filtering, policy:scope:<id>:cos pause indicator,
// draft Approve/Edit/Reject + <imp-confirm-gate> + expected_payload_sha256,
// ProofReceipt + UndoHint, 409 rollback, empty/offline states, light + dark + RTL).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { type CdpClient, connectCdp, findChromeBin, pressKey, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SHOT_DIR = process.env['COS_CDP_SHOT_DIR']?.trim() || '';

const NOW = 1_700_000_000_000;
const SHA_1 = '1'.repeat(64);
const SHA_2 = '2'.repeat(64);
const SHA_3 = '3'.repeat(64);

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

const COMP_CSS = [
  'badge', 'button', 'callout', 'chip', 'confirm_gate', 'decision_card', 'dialog',
  'icon', 'scroll', 'section', 'state_card', 'textarea', 'toast',
];

function buildHtml(): string {
  const links = COMP_CSS.map((c) => `<link rel="stylesheet" href="/ui/components/${c}.css">`).join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" style="color-scheme: light;">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>CoS Cockpit CDP</title>
  <link rel="stylesheet" href="/ui/theme/index.css">
  ${links}
  <link rel="stylesheet" href="/cos/cos.css">
  <style>
    html, body, #app { margin: 0; inline-size: 100%; block-size: 100%; }
  </style>
  <script type="importmap">
  {
    "imports": {
      "@imp/theme": "/ui/theme/index.js",
      "@imp/core/": "/ui/core/",
      "@imp/components/": "/ui/components/"
    }
  }
  </script>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    import { mountCosCockpit } from '/cos/cos_cockpit.js';
    window.__errors = [];
    window.addEventListener('error', (e) => window.__errors.push(String(e.message || e)));
    window.addEventListener('unhandledrejection', (e) => window.__errors.push(String(e.reason || e)));
    window.__navs = [];
    window.__mount = (opts = {}) => {
      if (window.__handle) window.__handle.dispose();
      const ac = new AbortController();
      window.__handle = mountCosCockpit(
        document.getElementById('app'),
        { signal: ac.signal, dispatch: (cmd, args) => { window.__navs.push({ cmd, args }); } },
        {
          viewerPrincipal: 'human:carol',
          now: () => ${NOW},
          confirmGuardMs: 0,
          ...opts,
        },
      );
      return window.__handle;
    };
    window.__mount();
  </script>
</body>
</html>`;
}

function resolveStatic(urlPath: string): string | null {
  if (urlPath.includes('..')) return null;
  if (urlPath.startsWith('/cos/')) {
    const rel = urlPath.slice('/cos/'.length);
    return rel.endsWith('.js')
      ? resolve(REPO_ROOT, 'packages/cos/ui/dist', rel)
      : resolve(REPO_ROOT, 'packages/cos/ui', rel);
  }
  if (urlPath.startsWith('/ui/components/')) {
    const rel = urlPath.slice('/ui/components/'.length);
    return rel.endsWith('.js')
      ? resolve(REPO_ROOT, 'clients/web/components/dist', rel)
      : resolve(REPO_ROOT, 'clients/web/components', rel);
  }
  if (urlPath.startsWith('/ui/core/')) {
    const rel = urlPath.slice('/ui/core/'.length);
    const parts = rel.split('/');
    if (parts.length === 2) {
      return resolve(REPO_ROOT, 'clients/web/core', parts[0]!, 'dist', parts[1]!);
    }
    return resolve(REPO_ROOT, 'clients/web/core/dist', rel);
  }
  if (urlPath.startsWith('/ui/theme/')) {
    const rel = urlPath.slice('/ui/theme/'.length);
    return rel.endsWith('.js')
      ? resolve(REPO_ROOT, 'clients/web/theme/dist', rel)
      : resolve(REPO_ROOT, 'clients/web/theme', rel);
  }
  return null;
}

interface MockNode {
  id: string;
  tags: string[];
  owner: string;
  version: number;
  updated_at: number;
  body: Record<string, unknown>;
}

function makeFixtureNodes(): MockNode[] {
  return [
    {
      id: 'inbox:1',
      tags: ['inbox', 'status:pending', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW - 10,
      body: {
        scope_id: 'proj-alpha',
        attention_reason: 'decision',
        preview_summary: 'Reply to issue 412',
        draft_id: 'cos:draft:proj-alpha:d-1',
        approver_principal: 'human:carol',
        target_tool: 'github_issue_comment',
        on_edit: 'draft_reply',
      },
    },
    {
      id: 'inbox:2',
      tags: ['inbox', 'status:pending', 'scope_id:team-core'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW - 20,
      body: {
        scope_id: 'team-core',
        attention_reason: 'triage',
        title: 'Cycle-time p90 up 2x (2 consecutive runs)',
        target_tool: 'flywheel.friction_and_stall_watch',
      },
    },
    {
      id: 'cos:draft:proj-alpha:d-1',
      tags: ['cos.draft', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 2,
      updated_at: NOW,
      body: {
        scope_id: 'proj-alpha',
        loop_run_id: 'cos:run:proj-alpha:1',
        target_tool: 'github_issue_comment',
        stage_policy: 'always_review',
        approver_principal: 'human:carol',
        payload_sha256: SHA_1,
        preview_summary: 'Reply to issue 412 (unanswered 25h)',
        payload: { repo: 'acme/impromptu', issue_number: 412, body: 'Thanks! Looking into this \u202Enow.' },
        hwm_trust_class: 'untrusted_external',
        created_at_ms: NOW - 100,
      },
    },
    {
      id: 'cos:draft:proj-alpha:d-2',
      tags: ['cos.draft', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW - 200,
      body: {
        scope_id: 'proj-alpha',
        loop_run_id: 'cos:run:proj-alpha:2',
        target_tool: 'github_issue_comment',
        stage_policy: 'always_review',
        approver_principal: 'human:carol',
        payload_sha256: SHA_2,
        preview_summary: 'Follow up on issue 419',
        payload: { issue_number: 419, body: 'Can you share a minimal repro?' },
        hwm_trust_class: 'model_generated',
        created_at_ms: NOW - 200,
      },
    },
    {
      id: 'cos:draft:proj-alpha:d-3',
      tags: ['cos.draft', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW - 300,
      body: {
        scope_id: 'proj-alpha',
        loop_run_id: 'cos:run:proj-alpha:2',
        target_tool: 'github_issue_comment',
        stage_policy: 'always_review',
        approver_principal: 'human:carol',
        payload_sha256: SHA_3,
        preview_summary: 'Nudge stale PR 88',
        payload: { pr: 88, body: 'Friendly ping on review.' },
        hwm_trust_class: 'internal_tool',
        created_at_ms: NOW - 300,
      },
    },
    {
      id: 'cos:commit:proj-alpha:c-1',
      tags: ['cos.commitment', 'scope_id:proj-alpha'],
      owner: 'human:carol',
      version: 1,
      updated_at: NOW,
      body: {
        scope_id: 'proj-alpha',
        title: 'Reply to scoped-state design comment',
        owner_principal: 'human:carol',
        counterparty: 'human:alice',
        due_at_ms: NOW - 7_200_000,
        hwm_trust_class: 'verified_human',
      },
    },
    {
      id: 'cos:commit:personal:c-2',
      tags: ['cos.commitment', 'scope_id:personal'],
      owner: 'human:alice',
      version: 1,
      updated_at: NOW,
      body: {
        scope_id: 'personal',
        title: 'Renew domain registration',
        owner_principal: 'human:alice',
        counterparty: 'human:carol',
        due_at_ms: NOW + 61 * 86_400_000,
        hwm_trust_class: 'verified_human',
      },
    },
    {
      id: 'cos:run:proj-alpha:1',
      tags: ['cos.loop_run', 'status:paused_human', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 10,
      updated_at: NOW,
      body: {
        scope_id: 'proj-alpha',
        loop_def_id: 'cos:loop_def:github:issue_followup',
        current_step: 'draft_reply',
        iteration: 2,
        budget: { tokens: 36400, steps: 45 },
        subject_key: 'acme/impromptu#412',
        hwm_trust_class: 'untrusted_external',
        updated_at_ms: NOW,
      },
    },
    {
      id: 'cos:run:proj-alpha:2',
      tags: ['cos.loop_run', 'status:sleeping', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 4,
      updated_at: NOW - 50,
      body: {
        scope_id: 'proj-alpha',
        loop_def_id: 'cos:loop_def:github:issue_followup',
        current_step: 'check',
        iteration: 1,
        budget: { tokens: 40000, steps: 48 },
        subject_key: 'acme/impromptu#419',
        hwm_trust_class: 'internal_tool',
        updated_at_ms: NOW - 50,
      },
    },
    {
      id: 'cos:trigger_def:github:issue_activity',
      tags: ['cos.trigger_def', 'status:available', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW,
      body: {
        id: 'issue_activity',
        title: 'GitHub issue or comment synced',
        provider_pkg: 'github',
        provider_ring: 'ring1a',
        provider_sha256: SHA_1,
        listener_kind: 'signal',
        coalesce_window_ms: 120_000,
      },
    },
    {
      id: 'cos:trigger_def:media:weekday_digest',
      tags: ['cos.trigger_def', 'status:available', 'scope_id:personal'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW,
      body: {
        id: 'weekday_digest',
        title: 'Weekday media digest window',
        provider_pkg: 'media',
        provider_ring: 'ring1a',
        provider_sha256: SHA_2,
        listener_kind: 'schedule',
        schedule: '0 14 * * 1-5',
      },
    },
    {
      id: 'cos:trigger_def:flywheel:health',
      tags: ['cos.trigger_def', 'status:available', 'scope_id:team-core'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW,
      body: {
        id: 'health_and_control',
        title: 'Flywheel health snapshot',
        provider_pkg: 'flywheel',
        provider_ring: 'ring1a',
        provider_sha256: SHA_3,
        listener_kind: 'signal',
        coalesce_window_ms: 120_000,
      },
    },
    {
      id: 'cos:loop_def:github:issue_followup',
      tags: ['cos.loop_def', 'status:available', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: NOW,
      body: {
        id: 'issue_followup',
        title: 'Issue follow-up',
        provider_pkg: 'github',
        provider_ring: 'ring1a',
        provider_sha256: SHA_1,
        max_iterations: 6,
        min_cooldown_ms: 60_000,
        steps: [{ id: 'check' }, { id: 'wait_reply' }, { id: 'draft_reply' }, { id: 'send_approved' }],
      },
    },
    {
      id: 'cos:binding:proj-alpha:1',
      tags: ['cos.loop_binding', 'scope_id:proj-alpha'],
      owner: 'human:carol',
      version: 1,
      updated_at: NOW,
      body: {
        scope_id: 'proj-alpha',
        loop_def_id: 'cos:loop_def:github:issue_followup',
        enabled: true,
      },
    },
    {
      id: 'kn-cos-pref-1',
      tags: ['artifact', 'kb:proposed', 'cos:preference_proposal', 'status:proposed', 'scope_id:proj-alpha'],
      owner: 'human:alice',
      version: 1,
      updated_at: NOW,
      body: {
        scope_id: 'proj-alpha',
        title: 'Proposed preference: Quiet repeated alerts (nudge)',
        category: 'nudge',
        origin: 'open_channel',
        evidence_count: 2,
        owner_principal: 'human:carol',
        proposal_sha256: SHA_1,
      },
    },
  ];
}

describe('packages/cos/ui headless Chrome CDP', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: Server;
  let baseUrl = '';
  let chrome: ChildProcess;
  let cdp: CdpClient;
  let tmpDir = '';
  let nodes: MockNode[] = [];
  let policies = new Map<string, MockNode>();
  let seq = 100;
  let failNextConflict = false;
  let controlCalls: Array<Record<string, unknown>> = [];

  const resetMock = () => {
    nodes = makeFixtureNodes();
    policies = new Map([
      [
        'policy:scope:team-core:cos',
        {
          id: 'policy:scope:team-core:cos',
          tags: ['policy', 'scope_id:team-core'],
          owner: 'human:carol',
          version: 3,
          updated_at: NOW,
          body: { paused: true, pause_reason: 'incident freeze' },
        },
      ],
    ]);
    seq = 100;
    failNextConflict = false;
    controlCalls = [];
  };

  async function evalJs<T>(expression: string): Promise<T> {
    const res = await cdp.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = res['exceptionDetails'];
    if (exc) throw new Error(`CDP eval error: ${JSON.stringify(exc)}`);
    return (res['result'] as { value: T }).value;
  }

  async function waitFor(expr: string, timeoutMs = 6000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await evalJs<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`Timed out waiting for: ${expr}`);
  }

  async function clickSelector(sel: string): Promise<void> {
    const pt = await evalJs<{ x: number; y: number; hit: string; inside: boolean } | null>(`(() => {
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) return null;
      el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return null;
      const x = r.left + r.width / 2;
      const y = r.top + r.height / 2;
      const top = document.elementFromPoint(x, y);
      return { x, y, hit: top ? top.tagName + '.' + top.className : 'null', inside: Boolean(top && el.contains(top)) };
    })()`);
    assert.ok(pt, `element not visible for click: ${sel}`);
    assert.ok(pt.inside, `element ${sel} occluded at (${pt.x},${pt.y}) by ${pt.hit}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  }

  async function maybeShot(name: string): Promise<void> {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(res['data']), 'base64'));
  }

  before(async () => {
    if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
    resetMock();
    server = createServer((req, res) => {
      const url = (req.url ?? '/').split('?')[0]!;
      if (req.method === 'GET' && url === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'] });
        res.end(buildHtml());
        return;
      }
      if (req.method === 'GET') {
        const fp = resolveStatic(url);
        if (fp && existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
        res.writeHead(404);
        res.end('not found');
        return;
      }
      if (req.method === 'POST') {
        let raw = '';
        req.on('data', (c) => { raw += String(c); });
        req.on('end', () => {
          const body = JSON.parse(raw || '{}') as Record<string, unknown>;
          res.setHeader('content-type', 'application/json');
          if (url === '/api/v1/query') {
            const q = body['query'] as { tag: string; require_tags?: string[] };
            const want = [q.tag, ...(q.require_tags ?? [])];
            const items = nodes.filter((n) => want.every((t) => n.tags.includes(t))).map((node) => ({ node }));
            res.writeHead(200);
            res.end(JSON.stringify({ head_seq: seq, result: { items, exhausted: true } }));
            return;
          }
          if (url === '/api/v1/read') {
            const id = (body['read'] as { Node: { id: string } }).Node.id;
            const found = policies.get(id) ?? nodes.find((n) => n.id === id) ?? null;
            res.writeHead(200);
            res.end(JSON.stringify({ head_seq: seq, result: { Node: found } }));
            return;
          }
          if (url === '/api/v1/commit') {
            const ops = Array.isArray(body['ops']) ? (body['ops'] as Array<Record<string, unknown>>) : [];
            const cmdOp = ops.find((o) => {
              const pn = o['PutNode'] as { tags?: string[]; node?: { tags?: string[] } } | undefined;
              const tags = pn?.tags ?? pn?.node?.tags ?? [];
              return tags.includes('agent_command');
            });
            if (!cmdOp) {
              const pres = Array.isArray(body['preconditions']) ? (body['preconditions'] as Array<Record<string, unknown>>) : [];
              if (failNextConflict) {
                failNextConflict = false;
                res.writeHead(409);
                res.end(JSON.stringify({ error: 'stale version' }));
                return;
              }
              for (const p of pres) {
                const nv = p['NodeVersion'] as { id: string; expected: number } | undefined;
                if (!nv) continue;
                const curVer = nodes.find((n) => n.id === nv.id)?.version ?? 0;
                if (curVer !== nv.expected) {
                  res.writeHead(409);
                  res.end(JSON.stringify({ error: `version conflict on ${nv.id}: expected ${nv.expected}, got ${curVer}` }));
                  return;
                }
              }
              for (const o of ops) {
                const put = o['PutNode'] as { id: string; tags: string[]; owner: string; body: Record<string, unknown> } | undefined;
                if (put) {
                  const idx = nodes.findIndex((n) => n.id === put.id);
                  const next: MockNode = { id: put.id, tags: put.tags, owner: put.owner, version: idx >= 0 ? nodes[idx]!.version + 1 : 1, updated_at: NOW + seq, body: put.body };
                  if (idx >= 0) nodes[idx] = next; else nodes.push(next);
                }
              }
              seq += 1;
              res.writeHead(200);
              res.end(JSON.stringify({ ok: true, head_seq: seq }));
              return;
            }
            const pn = (cmdOp?.['PutNode'] ?? {}) as {
              body?: Record<string, unknown>;
              tags?: string[];
              node?: { body?: Record<string, unknown>; tags?: string[] };
            };
            const cmdBody = pn.body ?? pn.node?.body ?? {};
            const cmdTags = pn.tags ?? pn.node?.tags ?? [];
            const params = (cmdBody['params'] ?? {}) as Record<string, unknown>;
            controlCalls.push({
              ...params,
              __op: cmdBody['op'],
              __door: cmdBody['door'],
              __approval: cmdBody['approval'] ?? null,
              __tags: cmdTags,
            });
            if (failNextConflict) {
              failNextConflict = false;
              res.writeHead(409);
              res.end(JSON.stringify({ error: 'stale version' }));
              return;
            }
            seq += 1;
            const action = String(params['action']);
            const runId = String(params['run_id'] ?? 'cos:run:proj-alpha:1');
            const draftId = typeof params['draft_id'] === 'string' ? params['draft_id'] : '';
            if (draftId && (action === 'approve_draft' || action === 'reject_draft' || action === 'edit_draft')) {
              const d = nodes.find((n) => n.id === draftId);
              if (d) d.body['approval_decision'] = action.replace('_draft', 'ed');
              const ib = nodes.find((n) => n.body['draft_id'] === draftId);
              if (ib) ib.tags = ib.tags.map((t) => (t === 'status:pending' ? 'status:resolved' : t));
            }
            if (action === 'pause_run' || action === 'resume_run' || action === 'kick_run') {
              const r = nodes.find((n) => n.id === runId);
              const next = action === 'pause_run' ? 'paused' : 'ready';
              if (r) r.tags = r.tags.map((t) => (t.startsWith('status:') ? `status:${next}` : t));
            }
            res.writeHead(200);
            res.end(JSON.stringify({ ok: true, head_seq: seq }));
            return;
          }
          res.writeHead(404);
          res.end('{}');
        });
        return;
      }
      res.writeHead(405);
      res.end();
    });
    await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'cos-cdp-'));
    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--remote-debugging-port=0',
        `--user-data-dir=${tmpDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 15_000);
      chrome.stderr?.on('data', (d) => {
        buf += String(d);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) {
          clearTimeout(timer);
          res(m[1]!);
        }
      });
      chrome.on('exit', (code) => {
        clearTimeout(timer);
        rej(new Error(`Chrome exited ${code}: ${buf}`));
      });
    });
    const browser = await connectCdp(wsUrl);
    const created = await browser.send('Target.createTarget', { url: 'about:blank' });
    const targetId = String(created['targetId']);
    const pageWs = wsUrl.replace(/\/devtools\/browser\/.*$/, `/devtools/page/${targetId}`);
    browser.close();
    cdp = await connectCdp(pageWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
  });

  after(async () => {
    try { cdp?.close(); } catch { /* noop */ }
    if (chrome && chrome.exitCode === null) {
      await new Promise<void>((res) => {
        const t = setTimeout(res, 2000);
        chrome.once('exit', () => { clearTimeout(t); res(); });
        try { chrome.kill('SIGKILL'); } catch { clearTimeout(t); res(); }
      });
    }
    try { server?.close(); } catch { /* noop */ }
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });

  it('renders 5 bands, Listening pill, themes, mobile/desktop/RTL, and executes draft + undo flows', async () => {
    resetMock();
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
    });
    await cdp.send('Page.navigate', { url: baseUrl });
    await waitFor(`document.querySelectorAll('[data-draft-id]').length === 3`);

    const summary = await evalJs<{
      bands: string[];
      pillState: string | null;
      pillText: string;
      scopeBarHidden: boolean;
      pausedPolicy: string | null;
      routinesOpen: boolean;
      overflow: boolean;
      maxBadgeH: number;
      minFontPx: number;
      hasKanban: boolean;
      payloadEscaped: boolean;
      errors: string[];
    }>(`(() => {
      const bands = Array.from(document.querySelectorAll('[data-cos-band]')).map((e) => e.dataset.cosBand);
      const pill = document.querySelector('[data-part="header-listening-pill"]');
      const badges = Array.from(document.querySelectorAll('.cos-root imp-badge'));
      const maxBadgeH = Math.max(0, ...badges.map((b) => b.getBoundingClientRect().height));
      let minFontPx = 999;
      for (const el of document.querySelectorAll('.cos-root *')) {
        if (!el.textContent?.trim() || el.children.length > 0) continue;
        const r = el.getBoundingClientRect();
        if (r.width === 0 || r.height === 0) continue;
        minFontPx = Math.min(minFontPx, parseFloat(getComputedStyle(el).fontSize));
      }
      const root = document.querySelector('.cos-root');
      const payload = document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-1"] [data-part="draft-payload"]')?.textContent ?? '';
      return {
        bands,
        pillState: pill?.getAttribute('data-listening-state') ?? null,
        pillText: pill?.textContent?.trim() ?? '',
        scopeBarHidden: document.querySelector('[data-part="scope-bar"]')?.hidden ?? true,
        pausedPolicy: document.querySelector('[data-scope-policy="team-core"]')?.getAttribute('data-paused') ?? null,
        routinesOpen: document.querySelector('[data-cos-band="routines"]')?.hasAttribute('open') ?? true,
        overflow: document.documentElement.scrollWidth > window.innerWidth || (root ? root.scrollWidth > root.clientWidth + 1 : false),
        maxBadgeH,
        minFontPx,
        hasKanban: /kanban|in_progress|in_review/i.test(root?.textContent ?? ''),
        payloadEscaped: !payload.includes('\\u202E') && payload.includes('Thanks!'),
        errors: window.__errors,
      };
    })()`);

    assert.deepEqual(summary.errors, []);
    assert.deepEqual(summary.bands, ['attention', 'drafts', 'commitments', 'loops', 'routines']);
    assert.equal(summary.pillState, 'listening');
    assert.equal(summary.pillText, 'Listening · 2/3');
    assert.equal(summary.scopeBarHidden, false);
    assert.equal(summary.pausedPolicy, 'true');
    assert.equal(summary.routinesOpen, false);
    assert.equal(summary.overflow, false);
    assert.ok(summary.maxBadgeH <= 24.5, `badge height ${summary.maxBadgeH}px > 24px`);
    assert.ok(summary.minFontPx >= 11, `font size ${summary.minFontPx}px < 11px`);
    assert.equal(summary.hasKanban, false);
    assert.equal(summary.payloadEscaped, true);

    await maybeShot('desktop-light-1440x900');

    // Dark theme (terminal-one-dark) + expand Routines band.
    await evalJs(`(() => {
      document.documentElement.dataset.theme = 'terminal-one-dark';
      document.documentElement.style.colorScheme = 'dark';
    })()`);
    await clickSelector('[data-cos-band="routines"] [data-part="trigger"]');
    await waitFor(`document.querySelector('[data-cos-band="routines"]')?.hasAttribute('open') === true`);
    await new Promise((r) => setTimeout(r, 250));
    await maybeShot('desktop-dark-1440x900');

    // Mobile 443x862 + RTL overflow check.
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443, height: 862, deviceScaleFactor: 1, mobile: true,
    });
    await new Promise((r) => setTimeout(r, 120));
    assert.equal(
      await evalJs<boolean>(`document.documentElement.scrollWidth <= window.innerWidth`),
      true,
      'no horizontal overflow at 443x862',
    );
    await maybeShot('mobile-dark-443x862');
    await evalJs(`document.documentElement.dir = 'rtl'`);
    assert.equal(
      await evalJs<boolean>(`document.documentElement.scrollWidth <= window.innerWidth`),
      true,
      'no horizontal overflow in RTL at 443x862',
    );
    await evalJs(`(() => {
      document.documentElement.dir = 'ltr';
      document.documentElement.dataset.theme = 'default';
      document.documentElement.style.colorScheme = 'light';
    })()`);
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
    });

    // Scope chip filter -> paused team-core flips Listening pill to paused, then back to All.
    await clickSelector('imp-chip[data-scope="team-core"] button, imp-chip[data-scope="team-core"]');
    await waitFor(`document.querySelector('[data-part="header-listening-pill"]')?.getAttribute('data-listening-state') === 'paused'`);
    await clickSelector('imp-chip[data-scope="all"] button, imp-chip[data-scope="all"]');
    await waitFor(`document.querySelectorAll('[data-draft-id]').length === 3`);

    // Edit prompt symmetric roundtrip: open -> 2nd tap close -> open -> Escape close -> open -> submit.
    const editBtn = '[data-draft-id="cos:draft:proj-alpha:d-2"] imp-button[data-action="edit-toggle"]';
    await clickSelector(editBtn);
    await waitFor(`document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] [data-part="draft-prompt"]')?.dataset.mode === 'edit'`);
    await clickSelector(editBtn);
    await waitFor(`!document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] [data-part="draft-prompt"]')`);
    await clickSelector(editBtn);
    await waitFor(`Boolean(document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] [data-part="draft-prompt"]'))`);
    await pressKey(cdp, 'Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] [data-part="draft-prompt"]')`);
    await clickSelector(editBtn);
    await waitFor(`Boolean(document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] imp-textarea'))`);
    await evalJs(`(() => {
      const ta = document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-2"] imp-textarea');
      ta.value = 'Ask for OS version too';
      ta.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
    })()`);
    await clickSelector('[data-draft-id="cos:draft:proj-alpha:d-2"] imp-button[data-action="submit-edit"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '101'`);
    assert.equal(controlCalls[0]!['action'], 'edit_draft');
    assert.equal(controlCalls[0]!['scope_id'], 'proj-alpha');
    assert.ok((controlCalls[0]!['__tags'] as string[]).includes('scope_id:proj-alpha'));
    assert.equal(controlCalls[0]!['expected_payload_sha256'], SHA_2);
    assert.equal(controlCalls[0]!['reason'], 'Ask for OS version too');

    // Reject with 409 conflict rolls back draft and preserves prompt, then retry succeeds.
    failNextConflict = true;
    await clickSelector('[data-draft-id="cos:draft:proj-alpha:d-3"] imp-button[data-action="reject-toggle"]');
    await waitFor(`Boolean(document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-3"] imp-button[data-action="submit-reject"]'))`);
    await clickSelector('[data-draft-id="cos:draft:proj-alpha:d-3"] imp-button[data-action="submit-reject"]');
    await waitFor(`Boolean(document.querySelector('[data-part="action-error"]'))`);
    assert.equal(
      await evalJs<boolean>(`Boolean(document.querySelector('[data-draft-id="cos:draft:proj-alpha:d-3"]'))`),
      true,
      'draft restored after 409 rollback',
    );
    await clickSelector('[data-draft-id="cos:draft:proj-alpha:d-3"] imp-button[data-action="submit-reject"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '102'`);
    assert.equal(controlCalls[2]!['action'], 'reject_draft');
    assert.equal(controlCalls[2]!['expected_payload_sha256'], SHA_3);

    // Approve via real <imp-confirm-gate> -> ProofReceipt -> click UndoHint.
    await clickSelector('[data-draft-id="cos:draft:proj-alpha:d-1"] imp-button[data-action="approve-draft"]');
    await waitFor(`Boolean(document.querySelector('imp-confirm-gate button[data-part="confirm"]'))`);
    await clickSelector('imp-confirm-gate button[data-part="confirm"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '103'`);
    assert.equal(controlCalls[3]!['action'], 'approve_draft');
    assert.equal(controlCalls[3]!['__op'], 'cos.control');
    assert.equal(controlCalls[3]!['__door'], 'one_way');
    assert.equal(
      (controlCalls[3]!['__approval'] as { approved_by?: string } | null)?.approved_by,
      'human:carol',
    );
    assert.equal(controlCalls[3]!['expected_payload_sha256'], SHA_1);
    assert.equal(controlCalls[3]!['scope_id'], 'proj-alpha');
    assert.ok((controlCalls[3]!['__tags'] as string[]).includes('scope_id:proj-alpha'));
    assert.equal(controlCalls[3]!['provenance'], 'directive');

    await clickSelector('[data-part="proof-receipt"] imp-button[data-action="undo-receipt"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '104'`);
    assert.equal(controlCalls[4]!['action'], 'pause_run');
    assert.equal(controlCalls[4]!['scope_id'], 'proj-alpha');
    assert.ok((controlCalls[4]!['__tags'] as string[]).includes('scope_id:proj-alpha'));
    assert.equal(
      await evalJs<string | null>(`document.querySelector('[data-run-id="cos:run:proj-alpha:1"]')?.dataset.status ?? null`),
      'paused',
    );

    // Run-row resume and cancel buttons also forward scope_id + scope_id:<id> tag.
    await clickSelector('[data-run-id="cos:run:proj-alpha:1"] imp-button[data-action="resume-run"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '105'`);
    assert.equal(controlCalls[5]!['action'], 'resume_run');
    assert.equal(controlCalls[5]!['scope_id'], 'proj-alpha');
    assert.ok((controlCalls[5]!['__tags'] as string[]).includes('scope_id:proj-alpha'));

    await clickSelector('[data-run-id="cos:run:proj-alpha:1"] imp-button[data-action="cancel-run"]');
    await waitFor(`Boolean(document.querySelector('imp-confirm-gate button[data-part="confirm"]'))`);
    await clickSelector('imp-confirm-gate button[data-part="confirm"]');
    await waitFor(`document.querySelector('[data-part="proof-receipt"]')?.dataset.storeSeq === '106'`);
    assert.equal(controlCalls[6]!['action'], 'cancel_run');
    assert.equal(controlCalls[6]!['scope_id'], 'proj-alpha');
    assert.ok((controlCalls[6]!['__tags'] as string[]).includes('scope_id:proj-alpha'));

    // Offline state keeps snapshot and flips Listening pill to offline.
    await evalJs(`window.__handle.setOffline(true)`);
    await waitFor(`document.querySelector('[data-part="header-listening-pill"]')?.getAttribute('data-listening-state') === 'offline'`);
    assert.equal(
      await evalJs<boolean>(`Boolean(document.querySelector('[data-part="offline-banner"]'))`),
      true,
    );

    // Empty state + N == 0/1 zero-chrome scope bar.
    nodes = [];
    policies.clear();
    await evalJs(`window.__mount()`);
    await waitFor(`Boolean(document.querySelector('[data-part="empty-state"]'))`);
    assert.equal(
      await evalJs<boolean>(`document.querySelector('[data-part="scope-bar"]')?.hidden === true`),
      true,
    );
    assert.equal(
      await evalJs<string | null>(`document.querySelector('[data-part="header-listening-pill"]')?.getAttribute('data-listening-state') ?? null`),
      'idle',
    );
    assert.deepEqual(await evalJs<string[]>(`window.__errors`), []);
  });

  it('task-7502: renders <imp-decision-card> for canonical & legacy 0-option decisions (keeping cos.draft on cos.control), Something else…, Discuss -> thread, 409 & resolved states', async () => {
    resetMock();
    nodes = [
      {
        id: 'inb-dec-42',
        tags: ['inbox', 'status:pending', 'attention:decision', 'decision:v1', 'waiting:human:carol', 'scope_id:proj-alpha', 'channel:ops'],
        owner: 'agent:lead',
        version: 2,
        updated_at: NOW - 1_000,
        body: {
          scope_id: 'proj-alpha',
          inbox_kind: 'decision_request',
          attention_reason: 'decision',
          status: 'pending',
          decision_status: 'open',
          requested_by: 'agent:lead',
          approver_principal: 'human:carol',
          channel: 'ops',
          thread_id: 'msg-origin-42',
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
      },
      {
        id: 'inbox_decision_legacy_1',
        tags: ['inbox', 'status:pending', 'attention:decision', 'scope_id:proj-alpha'],
        owner: 'agent:lead',
        version: 1,
        updated_at: NOW - 2_000,
        body: {
          scope_id: 'proj-alpha',
          inbox_kind: 'decision_request',
          attention_reason: 'decision',
          status: 'pending',
          approver_principal: 'human:carol',
          title: 'Preferred archive retention window?',
          context: 'Legacy prompt with no preset options.',
          options: [],
        },
      },
      {
        id: 'inb-draft-guard',
        tags: ['inbox', 'status:pending', 'attention:decision', 'scope_id:proj-alpha'],
        owner: 'agent:cos',
        version: 1,
        updated_at: NOW - 3_000,
        body: {
          scope_id: 'proj-alpha',
          inbox_kind: 'decision_request',
          attention_reason: 'decision',
          status: 'pending',
          approver_principal: 'human:carol',
          draft_id: 'cos:draft:proj-alpha:d-1',
          title: 'Approve outbound draft reply',
        },
      },
    ];
    policies.clear();
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await evalJs(`
      document.documentElement.dataset.theme = 'default';
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      document.documentElement.dir = 'ltr';
      window.__navs = [];
      window.__errors = [];
      window.__mount({ onSnooze: () => {} });
    `);
    await waitFor(`document.querySelectorAll('imp-decision-card[data-canonical="true"]').length === 2`);

    // cos.draft-linked row stays a plain .cos-row, never an <imp-decision-card>.
    assert.equal(await evalJs<string | null>(`document.querySelector('[data-attention-id="inb-draft-guard"]')?.tagName ?? null`), 'DIV');
    // Direct Snooze 3h has no misleading menu ARIA attrs in CoS Cockpit.
    assert.deepEqual(
      await evalJs(`(() => {
        const s = document.querySelector('[data-attention-id="inb-dec-42"] [data-action="snooze"]');
        return { text: s?.textContent?.trim(), hasPopup: s?.getAttribute('aria-haspopup'), expanded: s?.getAttribute('aria-expanded') };
      })()`),
      { text: 'Snooze 3h', hasPopup: null, expanded: null },
    );
    // P1.1: explicit '' and 'agent:bot' disable decision buttons & block mutations; undefined resolves meta / getViewerUserName.
    for (const badViewer of ['', 'agent:bot']) {
      await evalJs(`window.__mount({ viewerPrincipal: ${JSON.stringify(badViewer)}, onSnooze: () => {} });`);
      await waitFor(`document.querySelectorAll('imp-decision-card[data-canonical="true"]').length === 2`);
      const allDisabled = await evalJs<boolean>(`(() => {
        const c = document.querySelector('[data-attention-id="inb-dec-42"]');
        const ctrls = [...c.querySelectorAll('[data-action="choose-option"], [data-part="decision-note-input"], [data-action="submit-other"]')];
        return ctrls.length === 5 && ctrls.every((b) => b.hasAttribute('disabled') || b.disabled === true) && !c.querySelector('[data-part="mic"]');
      })()`);
      assert.equal(allDisabled, true, `viewerPrincipal=${JSON.stringify(badViewer)} must disable decision actions`);
    }
    await evalJs(`
      const m = document.createElement('meta');
      m.name = 'imp-viewer-principal';
      m.content = 'human:alice';
      document.head.appendChild(m);
      window.__mount({ viewerPrincipal: undefined, getViewerUserName: () => 'carol', onSnooze: () => {} });
    `);
    await waitFor(`document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-note-input"]')?.hasAttribute('disabled') === false && (document.querySelector('.cos-group-label')?.textContent || '').includes('Needs attention (3)')`);
    await evalJs(`
      document.querySelector('meta[name="imp-viewer-principal"]')?.remove();
      window.__mount({ viewerPrincipal: undefined, getViewerUserName: () => 'carol', onSnooze: () => {} });
    `);
    await waitFor(`document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-note-input"]')?.hasAttribute('disabled') === false && (document.querySelector('.cos-group-label')?.textContent || '').includes('Waiting on me (3)')`);
    // Legacy 0-option card renders no empty options box, shows inline composer directly, omits separate buttons & mic (no speech2text provider).
    assert.deepEqual(
      await evalJs(`(() => {
        const c = document.querySelector('[data-attention-id="inbox_decision_legacy_1"]');
        return {
          hasOpts: Boolean(c.querySelector('[data-part="decision-options"]')),
          mode: c.querySelector('[data-part="decision-composer"]')?.dataset.mode || '',
          hasInput: Boolean(c.querySelector('[data-part="decision-note-input"]')),
          hasSend: Boolean(c.querySelector('[data-action="submit-other"]')),
          hasMic: Boolean(c.querySelector('[data-part="mic"]')),
          hasLegacyBtns: Boolean(c.querySelector('[data-action="other-direction"], [data-action="discuss"], [data-action="ask-question"]')),
        };
      })()`),
      { hasOpts: false, mode: 'discuss', hasInput: true, hasSend: true, hasMic: false, hasLegacyBtns: false },
    );

    // 0px horizontal overflow across 390x844, 443x862, 851x785, 1440x900 (Light + Dark) + >= 44x44px coarse hit targets.
    for (const [w, h, mobile] of [[390, 844, true], [443, 862, true], [851, 785, false], [1440, 900, false]] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
      for (const scheme of ['light', 'dark'] as const) {
        await evalJs(`
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
          new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const ov = await evalJs<{ doc: number; cardBleed: boolean }>(`(() => {
          const card = document.querySelector('[data-attention-id="inb-dec-42"]');
          const sec = card?.closest('imp-section');
          const cr = card?.getBoundingClientRect();
          const sr = sec?.getBoundingClientRect();
          return {
            doc: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            cardBleed: Boolean(cr && sr && (cr.left < sr.left - 0.5 || cr.right > sr.right + 0.5)),
          };
        })()`);
        assert.deepEqual(ov, { doc: 0, cardBleed: false }, `cos decision card ${w}x${h} ${scheme}: 0px overflow & contained in section`);
      }
      if (w === 390) {
        const small = await evalJs<Array<{ action: string; w: number; h: number }>>(`(() => {
          const out = [];
          for (const b of document.querySelectorAll('[data-attention-id="inb-dec-42"] :is(button, imp-button, input)')) {
            const inner = b.querySelector('button') || b;
            const r = inner.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.width < 44 || r.height < 44) out.push({ action: b.dataset.action || b.dataset.part || '', w: Math.round(r.width), h: Math.round(r.height) });
          }
          return out;
        })()`);
        assert.deepEqual(small, [], 'all visible mobile decision controls meet >= 44x44px');
        await evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove(); new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        await maybeShot('cos-decision-open-390-dark');
      }
    }
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await evalJs(`
      for (const t of document.querySelectorAll('imp-toast')) t.remove();
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    await maybeShot('cos-decision-open-1440-light');

    // Inline composer: blank Enter validation -> Escape stops propagation, clears error & blurs.
    await evalJs(`window.__escBubbled = 0; document.addEventListener('keydown', (e) => { if (e.key === 'Escape') window.__escBubbled += 1; });`);
    await clickSelector('[data-attention-id="inb-dec-42"] [data-part="decision-note-input"]');
    await pressKey(cdp, 'Enter');
    await waitFor(`document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-other-error"]')?.hidden === false`);
    await pressKey(cdp, 'Escape');
    await waitFor(`document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-other-error"]')?.hidden === true && document.activeElement !== document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-note-input"]')`);
    assert.equal(await evalJs<number>(`window.__escBubbled`), 0, 'Escape stopped inside inline composer');

    // Type + Send -> spawns strictly 1 deterministic seeded thread with user reply, navigates to chat, shows Discussing + Open thread →.
    await clickSelector('[data-attention-id="inb-dec-42"] [data-part="decision-note-input"]');
    await cdp.send('Input.insertText', { text: 'Can we check partner readiness?' });
    await clickSelector('[data-attention-id="inb-dec-42"] [data-action="submit-other"]');
    await waitFor(`window.__navs.length === 1 && Boolean(document.querySelector('[data-attention-id="inb-dec-42"] [data-part="decision-discussing-banner"]'))`);
    const navs = await evalJs<Array<{ cmd: string; args: Record<string, unknown> }>>(`window.__navs`);
    assert.deepEqual(navs[0], { cmd: 'workbench.navigate', args: { view: 'chat', thread: 'msg-discuss-74824fa6f4f4e512', channel: 'ops' } });
    assert.equal(nodes.filter((n) => n.tags.includes('message')).length, 1);
    assert.ok(String(nodes.find((n) => n.id === 'msg-discuss-74824fa6f4f4e512')!.body['body']).includes('**Reply:** Can we check partner readiness?'));
    assert.equal(nodes.find((n) => n.id === 'inb-dec-42')!.body['thread_id'], 'msg-origin-42');

    // Open thread → navigates to the same thread without spawning a second message.
    await clickSelector('[data-attention-id="inb-dec-42"] [data-action="open-discussion-thread"]');
    await waitFor(`window.__navs.length === 2`);
    assert.equal(nodes.filter((n) => n.tags.includes('message')).length, 1);

    // 409 conflict surfaces action-error without dropping the card; retry resolves and preserves discussion_thread_id.
    failNextConflict = true;
    await clickSelector('[data-attention-id="inb-dec-42"] [data-action="choose-option"][data-option-id="morning"]');
    await waitFor(`(document.querySelector('[data-part="action-error"]')?.textContent || '').includes('Conflict')`);
    assert.equal(await evalJs<boolean>(`Boolean(document.querySelector('[data-attention-id="inb-dec-42"]'))`), true);
    await clickSelector('[data-attention-id="inb-dec-42"] [data-action="choose-option"][data-option-id="morning"]');
    await waitFor(`!document.querySelector('[data-attention-id="inb-dec-42"]')`);
    for (let i = 0; i < 60 && nodes.find((n) => n.id === 'inb-dec-42')!.body['decision_status'] !== 'answered'; i++) {
      await new Promise((r) => setTimeout(r, 25));
    }
    const resolvedDec = nodes.find((n) => n.id === 'inb-dec-42')!;
    assert.equal(resolvedDec.body['decision_status'], 'answered');
    assert.equal(resolvedDec.body['answered_by'], 'human:carol', 'resolved via getViewerUserName -> human:carol, never human:owner');
    assert.ok(typeof resolvedDec.body['resolution_client_op_id'] === 'string' && String(resolvedDec.body['resolution_client_op_id']).length > 0);
    assert.equal(resolvedDec.body['discussion_thread_id'], 'msg-discuss-74824fa6f4f4e512');

    // Legacy 0-option: inline Send starts discussion -> then inline composer switches to custom-reply resolve + Enter.
    await clickSelector('[data-attention-id="inbox_decision_legacy_1"] [data-part="decision-note-input"]');
    await cdp.send('Input.insertText', { text: 'Need compliance floor first' });
    await pressKey(cdp, 'Enter');
    await waitFor(`Boolean(document.querySelector('[data-attention-id="inbox_decision_legacy_1"] [data-part="decision-discussing-banner"]')) && document.querySelector('[data-attention-id="inbox_decision_legacy_1"] [data-part="decision-composer"]')?.dataset.mode === 'other' && document.querySelector('[data-attention-id="inbox_decision_legacy_1"] [data-part="decision-note-input"]')?.hasAttribute('disabled') === false`);
    await clickSelector('[data-attention-id="inbox_decision_legacy_1"] [data-part="decision-note-input"]');
    await cdp.send('Input.insertText', { text: 'Keep 90 days then archive' });
    await pressKey(cdp, 'Enter');
    await waitFor(`!document.querySelector('[data-attention-id="inbox_decision_legacy_1"]')`);
    for (let i = 0; i < 60 && nodes.find((n) => n.id === 'inbox_decision_legacy_1')!.body['status'] !== 'responded'; i++) {
      await new Promise((r) => setTimeout(r, 25));
    }
    const resolvedLeg = nodes.find((n) => n.id === 'inbox_decision_legacy_1')!;
    assert.equal(resolvedLeg.body['status'], 'responded');
    assert.equal(resolvedLeg.body['discussion_thread_id'], 'msg-discuss-4b8cf1e4032545b0');

    // Standalone resolved/answered <imp-decision-card> states (chosen option + custom text, XSS-safe, Light & Dark).
    await evalJs(`(async () => {
      const { renderCanonicalDecisionCard } = await import('/ui/components/decision_card.js');
      if (window.__handle) { window.__handle.dispose(); window.__handle = null; }
      for (const t of document.querySelectorAll('imp-toast')) t.remove();
      const app = document.getElementById('app');
      app.replaceChildren();
      const wrap = document.createElement('div');
      wrap.style.cssText = 'display:flex;flex-direction:column;gap:var(--imp-space-3);padding:var(--imp-space-4);max-inline-size:44rem;margin-inline:auto;background:var(--imp-surface-1);min-block-size:100%;box-sizing:border-box;';
      document.body.style.background = 'var(--imp-surface-1)';
      for (const dec of [
        {
          decision_id: 'inb-res-1', decision_status: 'resolved',
          headline: 'Choose rollout window for v2 auth',
          context: 'Canary passed a 48h soak with zero regressions across 3 regions.',
          evidence: [], options: [
            { id: 'morning', label: 'Tomorrow 9 AM', summary: 'Lowest traffic window with full on-call.', door: 'two_way' },
            { id: 'monday', label: 'Monday 10 AM', summary: 'Gives partners 2 extra days to verify.', door: 'two_way' },
          ],
          recommended_option_id: 'morning', chosen_option_id: 'morning', chosen_option_label: 'Tomorrow 9 AM',
          discussion_thread_id: 'msg-discuss-74824fa6f4f4e512', clarifications: [],
        },
        {
          decision_id: 'inb-res-2', decision_status: 'answered',
          headline: 'Preferred archive retention window?',
          context: 'Legacy prompt with no preset options.',
          evidence: [], options: [],
          answer_text: 'Keep 90 days then archive',
          discussion_thread_id: 'msg-discuss-4b8cf1e4032545b0', clarifications: [],
        },
      ]) {
        const card = document.createElement('imp-decision-card');
        card.setAttribute('kind', 'decision');
        const body = document.createElement('div');
        body.className = 'imp-decision-card-body';
        card.appendChild(body);
        renderCanonicalDecisionCard(document, dec, { host: body, onOpenThread: () => {} });
        wrap.appendChild(card);
      }
      app.appendChild(wrap);
    })()`);
    for (const [w, h, mobile] of [[1440, 900, false], [390, 844, true]] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
      for (const scheme of ['light', 'dark'] as const) {
        await evalJs(`
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
          new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        assert.equal(await evalJs<number>(`document.documentElement.scrollWidth - document.documentElement.clientWidth`), 0);
        await maybeShot(`decision-resolved-${w}-${scheme}`);
      }
    }
    assert.deepEqual(await evalJs<string[]>(`window.__errors`), []);
  });

  it('registers and lazily mounts block cos.cockpit and page cos via /cos/index.js in Chrome', async () => {
    const manifestToml = readFileSync(resolve(REPO_ROOT, 'packages/cos/ui/plugin.toml'), 'utf8');
    assert.match(manifestToml, /kind = "cos\.cockpit"/);
    assert.match(manifestToml, /id = "cos"/);
    assert.match(manifestToml, /widget = "cos\.cockpit"/);

    const out = await evalJs<{
      pluginName: string;
      widgetKind: string;
      registeredPlugin: string;
      unregistered: boolean;
      manifestKind: string;
      manifestMode: string;
      abortedReturnedUndefined: boolean;
      mountedRoot: boolean;
      sectionCount: number;
      afterDisposeChildren: number;
    }>(`(async () => {
      if (window.__handle) { window.__handle.dispose(); window.__handle = null; }
      const idx = await import('/cos/index.js');
      let registeredPlugin = '';
      let unregistered = false;
      const undo = idx.registerWorkbenchPlugin({
        registerPlugin(c) {
          registeredPlugin = c.plugin;
          return () => { unregistered = true; };
        },
      });
      undo();

      const defs = new Map();
      const hostAc = new AbortController();
      idx.registerWidgets(
        { register(manifest, opts) { defs.set(manifest.kind, { manifest, opts }); } },
        { signal: hostAc.signal, viewerPrincipal: 'human:carol', now: () => ${NOW}, confirmGuardMs: 0 },
      );
      const entry = defs.get('cos.cockpit');
      const app = document.getElementById('app');
      app.replaceChildren();
      app.dataset.view = 'cos';

      const abortedAc = new AbortController();
      abortedAc.abort();
      const abortedRes = entry.opts.factory(app, { signal: abortedAc.signal, dispatch: () => {} });

      const mountAc = new AbortController();
      const dispose = await entry.opts.factory(app, {
        signal: mountAc.signal,
        dispatch: (cmd, args) => { window.__navs.push({ cmd, args }); },
      });
      const end = Date.now() + 5000;
      while (Date.now() < end && app.querySelectorAll('imp-section').length < 5) {
        await new Promise((r) => setTimeout(r, 25));
      }
      const mountedRoot = app.children.length > 0;
      const sectionCount = app.querySelectorAll('imp-section').length;
      if (typeof dispose === 'function') dispose();
      mountAc.abort();
      hostAc.abort();
      return {
        pluginName: idx.COS_PLUGIN_NAME,
        widgetKind: idx.COS_WIDGET_KIND,
        registeredPlugin,
        unregistered,
        manifestKind: entry.manifest.kind,
        manifestMode: entry.manifest.mode,
        abortedReturnedUndefined: abortedRes === undefined,
        mountedRoot,
        sectionCount,
        afterDisposeChildren: app.children.length,
      };
    })()`);

    assert.equal(out.pluginName, 'cos');
    assert.equal(out.widgetKind, 'cos.cockpit');
    assert.equal(out.registeredPlugin, 'cos');
    assert.equal(out.unregistered, true);
    assert.equal(out.manifestKind, 'cos.cockpit');
    assert.equal(out.manifestMode, 'module');
    assert.equal(out.abortedReturnedUndefined, true);
    assert.equal(out.mountedRoot, true);
    assert.ok(out.sectionCount >= 5, `expected >= 5 CoS cockpit bands, got ${out.sectionCount}`);
    assert.equal(out.afterDisposeChildren, 0);
    assert.deepEqual(await evalJs<string[]>(`window.__errors`), []);
  });
});
