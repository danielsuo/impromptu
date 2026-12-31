// Fail-closed headless Chrome CDP suite for packages/automations/ui (`automations.automations`):
// empty state, creating Program-trigger & Agent-trigger automations, validation,
// edit + CAS 409 draft preservation, filtering, live Store SSE sync (create/update/
// pause/run/delete), edge-backed run history (skipped + next_check_after_s, fired +
// nested CallTraceEntry tree, failed + self-run skipped, Run now dispatchCommand),
// 0 ms optimistic pause/resume + 409 rollback, <imp-confirm-gate> tombstone delete,
// dark + light mode, desktop (1440x900) + mobile (390x844), zero overflow & errors.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { type Server, type ServerResponse, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  type CdpClient,
  connectCdp,
  findChromeBin,
  pressKey,
  resolveTmpParent,
  stopChromeAndCleanProfile,
} from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SHOT_DIR = process.env['IMP_SCREENSHOT_DIR']?.trim() || '';

const NOW = 1_767_200_000_000;

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

const COMP_CSS = [
  'badge', 'button', 'callout', 'chip', 'confirm_gate', 'dialog', 'drawer',
  'field', 'filter_box', 'icon', 'input', 'scroll', 'select', 'state_card',
  'switch', 'tabs', 'textarea', 'toast',
];

const ALLOWED_AUTOMATION_KEYS = new Set([
  'id', 'title', 'enabled', 'source', 'when', 'do', 'guardrails',
  'allowed_tools', 'timeout_s', 'budget', 'next_check_at_ms',
  'consecutive_failures', 'created_at_ms', 'updated_at_ms',
]);

interface StoreNode {
  id: string;
  tags: string[];
  owner: string;
  version: number;
  updated_at: number;
  body: Record<string, unknown>;
}

interface StoreEdge {
  src: string;
  dst: string;
  kind: string;
  created_at: number;
}

function buildHtml(): string {
  const links = COMP_CSS.map((c) => `<link rel="stylesheet" href="/ui/components/${c}.css">`).join('\n');
  return `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" style="color-scheme: dark;">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-static-shell" content="1">
  <title>Automations CDP</title>
  <link rel="stylesheet" href="/ui/theme/index.css">
  ${links}
  <link rel="stylesheet" href="/cron/automations.css">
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
  <script>
    window.__errors = [];
    window.__consoleErrors = [];
    const __origErr = console.error.bind(console);
    console.error = (...args) => {
      window.__consoleErrors.push(args.map((a) => String(a)).join(' '));
      __origErr(...args);
    };
    window.addEventListener('error', (e) => window.__errors.push(String(e.message || e)));
    window.addEventListener('unhandledrejection', (e) => window.__errors.push(String(e.reason || e)));
  </script>
  <script type="module">
    import { registerWidgets } from '/cron/index.js';
    import { clearToasts } from '@imp/components/toast.js';
    window.__clearToasts = () => clearToasts(document);
    window.__mount = async (opts = {}) => {
      if (window.__ac) window.__ac.abort();
      clearToasts(document);
      const ac = new AbortController();
      window.__ac = ac;
      let registered = null;
      registerWidgets(
        { register(manifest, entry) { registered = { manifest, entry }; } },
        {
          viewerPrincipal: 'human:carol',
          now: () => ${NOW},
          confirmGuardMs: 0,
          signal: ac.signal,
          ...opts,
        },
      );
      if (!registered) throw new Error('automations.automations failed to register');
      await registered.entry.factory(document.getElementById('app'), { signal: ac.signal });
      return registered.manifest.kind;
    };
    window.__ready = true;
  </script>
</body>
</html>`;
}

function resolveStatic(urlPath: string): string | null {
  if (urlPath.includes('..')) return null;
  if (urlPath.startsWith('/cron/')) {
    const rel = urlPath.slice('/cron/'.length);
    return rel.endsWith('.js')
      ? resolve(REPO_ROOT, 'packages/automations/ui/dist', rel)
      : resolve(REPO_ROOT, 'packages/automations/ui', rel);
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

function makeRichFixtures(): { nodes: StoreNode[]; edges: StoreEdge[] } {
  const mkRule = (
    id: string,
    title: string,
    enabled: boolean,
    source: Record<string, unknown>,
    when: Record<string, unknown>,
    doSpec: Record<string, unknown>,
    extra: Record<string, unknown> = {},
    oneShot = false,
  ): StoreNode => ({
    id: `automation:default:${id}`,
    tags: [
      'automation',
      'tenant:default',
      `source:${String(source['kind'])}`,
      enabled ? 'status:enabled' : 'status:paused',
      ...(oneShot ? ['one_shot'] : []),
    ],
    owner: 'human:carol',
    version: 1,
    updated_at: Number(extra['updated_at_ms'] ?? NOW - 60_000),
    body: {
      id,
      title,
      enabled,
      source,
      when,
      do: doSpec,
      guardrails: {
        ignore_self_runs: true,
        one_shot: oneShot,
        cooldown_s: 60,
        max_fires_per_hour: 20,
        max_depth: 3,
        max_consecutive_failures: 3,
      },
      allowed_tools: [],
      timeout_s: 60,
      consecutive_failures: 0,
      created_at_ms: NOW - 3_600_000,
      updated_at_ms: NOW - 60_000,
      ...extra,
    },
  });

  const rules: StoreNode[] = [
    mkRule(
      'release-watch',
      'Watch release pipeline & triage regressions',
      true,
      { kind: 'cron', expr: '*/10 * * * *', tz: 'UTC' },
      { kind: 'program', code: 'return { fire: input.changed, reason: "Digest changed" };', allowed_tools: [] },
      { kind: 'program', code: 'return await agent.invoke({ prompt: "Triage release", input });', allowed_tools: [] },
      { updated_at_ms: NOW - 120_000, next_check_at_ms: NOW + 300_000 },
      false,
    ),
    mkRule(
      'deploy-classifier',
      'Classify urgent deploy events in #ops',
      true,
      { kind: 'store_event', event_kind: 'store.emit', channel: 'ops', topic: 'deploy' },
      { kind: 'agent', prompt: 'Fire only when the deploy event reports a rollback or outage.', allowed_tools: [] },
      { kind: 'agent', prompt: 'Draft a concise incident summary with next steps.', allowed_tools: [] },
      { updated_at_ms: NOW - 240_000 },
      false,
    ),
    mkRule(
      'schema-guard',
      'Audit schema migration commits on main with very long descriptive automation title for truncation check',
      true,
      { kind: 'git_commit', repo: 'acme/impromptu', branch: 'main', path_glob: 'state/**' },
      { kind: 'program', code: 'return { fire: true, reason: "Schema path touched" };', allowed_tools: [] },
      { kind: 'agent', prompt: 'Check backward compatibility of the migration.', allowed_tools: [] },
      { updated_at_ms: NOW - 360_000 },
      false,
    ),
    mkRule(
      'ci-webhook-once',
      'Notify once when tag v0.4.0 webhook lands',
      false,
      { kind: 'webhook', provider: 'github', event: 'release' },
      { kind: 'agent', prompt: 'Confirm the release tag matches v0.4.0.', allowed_tools: [] },
      { kind: 'program', code: 'return { notified: true };', allowed_tools: [] },
      { updated_at_ms: NOW - 480_000, consecutive_failures: 2, next_check_at_ms: NOW + 900_000 },
      true,
    ),
    mkRule(
      'manual-smoke',
      'Manual workspace health check',
      true,
      { kind: 'manual' },
      { kind: 'program', code: 'return { fire: true, reason: "Manual check" };', allowed_tools: [] },
      { kind: 'program', code: 'return { healthy: true };', allowed_tools: [] },
      { updated_at_ms: NOW - 600_000 },
      false,
    ),
  ];

  const runs: StoreNode[] = [
    {
      id: 'automation_run:release-watch:run-skipped-1',
      tags: ['automation_run', 'automation:release-watch', 'when:skipped', 'status:skipped'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 120_000,
      body: {
        run_id: 'run-skipped-1',
        automation_id: 'release-watch',
        trace_id: 'trace-rel-004',
        source_kind: 'cron',
        started_at_ms: NOW - 120_045,
        finished_at_ms: NOW - 120_000,
        duration_ms: 45,
        when_decision: 'skipped',
        when_verdict: {
          fire: false,
          reason: 'Build is still processing; no state change.',
          next_check_after_s: 300,
        },
        do_status: 'skipped',
        do_output: null,
        evidence_blobs: [],
        usage: { tokens: 0, cost_micros: 0, steps: 1, agents: 0, repairs: 0 },
        children: [],
        disabled_after_run: false,
      },
    },
    {
      id: 'automation_run:release-watch:run-fired-1',
      tags: ['automation_run', 'automation:release-watch', 'when:fired', 'status:succeeded'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 600_000,
      body: {
        run_id: 'run-fired-1',
        automation_id: 'release-watch',
        trace_id: 'trace-rel-003',
        source_kind: 'cron',
        started_at_ms: NOW - 602_450,
        finished_at_ms: NOW - 600_000,
        duration_ms: 2450,
        when_decision: 'fired',
        when_verdict: {
          fire: true,
          reason: 'Two Linux integration checks changed from pass to fail.',
          args: { build_id: '42' },
        },
        do_status: 'succeeded',
        do_output: { verdict: 'flaky_retry_queued', build_id: '42', affected: 2 },
        evidence_blobs: ['blob:sha256:9f86d081884c7d65'],
        usage: { tokens: 1840, cost_micros: 0, steps: 3, agents: 1, repairs: 0 },
        children: [
          {
            run_id: 'hop-prog-1',
            parent_run_id: 'run-fired-1',
            trace_id: 'trace-rel-003',
            kind: 'program',
            remaining_depth: 2,
            status: 'succeeded',
            duration_ms: 2100,
            children: [
              {
                run_id: 'hop-agent-2',
                parent_run_id: 'hop-prog-1',
                trace_id: 'trace-rel-003',
                kind: 'agent',
                remaining_depth: 1,
                status: 'succeeded',
                duration_ms: 1920,
                children: [
                  {
                    run_id: 'hop-prog-3',
                    parent_run_id: 'hop-agent-2',
                    trace_id: 'trace-rel-003',
                    kind: 'program',
                    remaining_depth: 0,
                    status: 'succeeded',
                    duration_ms: 18,
                    children: [],
                  },
                ],
              },
            ],
          },
        ],
        disabled_after_run: false,
      },
    },
    {
      id: 'automation_run:release-watch:run-failed-1',
      tags: ['automation_run', 'automation:release-watch', 'when:fired', 'status:failed'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 1_200_000,
      body: {
        run_id: 'run-failed-1',
        automation_id: 'release-watch',
        trace_id: 'trace-rel-002',
        source_kind: 'manual',
        started_at_ms: NOW - 1_200_310,
        finished_at_ms: NOW - 1_200_000,
        duration_ms: 310,
        when_decision: 'fired',
        when_verdict: { fire: true, reason: 'Manual verification run.' },
        do_status: 'failed',
        do_error: {
          code: 'capability_escalation',
          message: 'Requested tool outside rule allowlist.',
          denied_tools: ['shell.exec'],
        },
        evidence_blobs: [],
        usage: { tokens: 0, cost_micros: 0, steps: 1, agents: 0, repairs: 0 },
        children: [],
        disabled_after_run: true,
      },
    },
    {
      id: 'automation_run:release-watch:run-self-1',
      tags: ['automation_run', 'automation:release-watch', 'when:skipped_self_run', 'status:skipped'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 1_800_000,
      body: {
        run_id: 'run-self-1',
        automation_id: 'release-watch',
        trace_id: 'trace-rel-001',
        source_kind: 'store_event',
        started_at_ms: NOW - 1_800_000,
        finished_at_ms: NOW - 1_800_000,
        duration_ms: 0,
        when_decision: 'skipped_self_run',
        do_status: 'skipped',
        evidence_blobs: [],
        usage: { tokens: 0, cost_micros: 0, steps: 0, agents: 0, repairs: 0 },
        children: [],
        disabled_after_run: false,
      },
    },
    {
      id: 'automation_run:deploy-classifier:run-dep-1',
      tags: ['automation_run', 'automation:deploy-classifier', 'when:fired', 'status:succeeded'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 300_000,
      body: {
        run_id: 'run-dep-1',
        automation_id: 'deploy-classifier',
        trace_id: 'trace-dep-001',
        source_kind: 'store_event',
        started_at_ms: NOW - 301_100,
        finished_at_ms: NOW - 300_000,
        duration_ms: 1100,
        when_decision: 'fired',
        when_verdict: { fire: true, reason: 'Canary rollback detected.' },
        do_status: 'succeeded',
        do_output: { summary: 'Rollback logged' },
        evidence_blobs: [],
        usage: { tokens: 410, cost_micros: 0, steps: 1, agents: 1, repairs: 0 },
        children: [],
        disabled_after_run: false,
      },
    },
    {
      id: 'automation_run:ci-webhook-once:run-wh-1',
      tags: ['automation_run', 'automation:ci-webhook-once', 'when:fired', 'status:failed'],
      owner: 'agent:cron',
      version: 1,
      updated_at: NOW - 900_000,
      body: {
        run_id: 'run-wh-1',
        automation_id: 'ci-webhook-once',
        trace_id: 'trace-wh-001',
        source_kind: 'webhook',
        started_at_ms: NOW - 900_500,
        finished_at_ms: NOW - 900_000,
        duration_ms: 500,
        when_decision: 'fired',
        when_verdict: { fire: true, reason: 'Tag v0.4.0 matched.' },
        do_status: 'failed',
        do_error: { code: 'timeout', message: 'Action timed out.' },
        evidence_blobs: [],
        usage: { tokens: 90, cost_micros: 0, steps: 1, agents: 1, repairs: 0 },
        children: [],
        disabled_after_run: false,
      },
    },
  ];

  const edges: StoreEdge[] = runs.map((r) => ({
    src: `automation:default:${String(r.body['automation_id'])}`,
    dst: `node:${r.id}`,
    kind: 'automation.run',
    created_at: r.updated_at,
  }));

  return { nodes: [...rules, ...runs], edges };
}

describe(
  'packages/automations/ui — Automations headless Chrome CDP',
  { skip: !CHROME && !REQUIRE_CDP ? 'Chrome binary not found' : false },
  () => {
    let server: Server | null = null;
    let baseUrl = '';
    let chrome: ChildProcess | null = null;
    let profileDir = '';
    let cdp: CdpClient;

    let nodes = new Map<string, StoreNode>();
    let edges: StoreEdge[] = [];
    let headSeq = 1;
    let commits: Array<Record<string, unknown>> = [];
    let unexpectedApiPaths: string[] = [];
    let forceNextConflict = false;
    let delayNextCommitMs = 0;
    const sseClients = new Set<ServerResponse>();

    const broadcast = (eventName: string, data: Record<string, unknown>): void => {
      const frame = `id: ${headSeq}\nevent: ${eventName}\ndata: ${JSON.stringify(data)}\n\n`;
      for (const res of sseClients) {
        try { res.write(frame); } catch { sseClients.delete(res); }
      }
    };

    const resetStore = (seed?: { nodes: StoreNode[]; edges: StoreEdge[] }): void => {
      nodes = new Map();
      edges = [];
      if (seed) {
        for (const n of seed.nodes) nodes.set(n.id, structuredClone(n));
        edges = structuredClone(seed.edges);
      }
      headSeq = 10;
      commits = [];
      forceNextConflict = false;
      delayNextCommitMs = 0;
    };

    const externalPutNode = (node: StoreNode, emit = true): void => {
      nodes.set(node.id, structuredClone(node));
      headSeq += 1;
      if (emit) {
        broadcast('store_event', {
          seq: headSeq,
          kind: 'node.put',
          target: node.id,
          created_at: NOW,
          payload: { node },
        });
      }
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

    async function waitFor(expr: string, timeoutMs = 8000): Promise<void> {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (await evalJs<boolean>(expr)) return;
        await new Promise((r) => setTimeout(r, 35));
      }
      throw new Error(`Timed out waiting for: ${expr}`);
    }

    async function waitFrames(count = 2): Promise<void> {
      await evalJs(`new Promise((r) => {
        let n = ${count};
        const step = () => (--n <= 0 ? r(true) : requestAnimationFrame(step));
        requestAnimationFrame(step);
      })`);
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

    async function setControlValue(hostSel: string, value: string): Promise<void> {
      const ok = await evalJs<boolean>(`(() => {
        const host = document.querySelector(${JSON.stringify(hostSel)});
        if (!host) return false;
        const ctl = host.querySelector('input, textarea');
        if (!ctl) return false;
        ctl.focus();
        ctl.value = ${JSON.stringify(value)};
        ctl.dispatchEvent(new Event('input', { bubbles: true }));
        ctl.dispatchEvent(new Event('change', { bubbles: true }));
        return true;
      })()`);
      assert.ok(ok, `could not set value on ${hostSel}`);
    }

    async function setViewport(width: number, height: number, mobile = false): Promise<void> {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width,
        height,
        deviceScaleFactor: mobile ? 2 : 1,
        mobile,
      });
      await waitFrames(3);
    }

    async function setTheme(theme: 'terminal-one-dark' | 'default'): Promise<void> {
      const scheme = theme === 'terminal-one-dark' ? 'dark' : 'light';
      await evalJs(`(() => {
        document.documentElement.dataset.theme = ${JSON.stringify(theme)};
        document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
      })()`);
      await waitFrames(2);
    }

    async function assertNoOverflow(label: string): Promise<void> {
      const m = await evalJs<{ doc: number; pane: number; drawer: number }>(`(() => {
        const de = document.documentElement;
        const pane = document.querySelector('.auto-pane');
        const drw = document.querySelector('.auto-drawer[open]');
        return {
          doc: de.scrollWidth - de.clientWidth,
          pane: pane ? pane.scrollWidth - pane.clientWidth : 0,
          drawer: drw ? drw.scrollWidth - drw.clientWidth : 0,
        };
      })()`);
      assert.ok(m.doc <= 1, `${label}: doc horizontal overflow ${m.doc}px`);
      assert.ok(m.pane <= 1, `${label}: pane horizontal overflow ${m.pane}px`);
      assert.ok(m.drawer <= 1, `${label}: drawer horizontal overflow ${m.drawer}px`);
    }

    async function maybeShot(name: string): Promise<void> {
      if (!SHOT_DIR) return;
      mkdirSync(SHOT_DIR, { recursive: true });
      await waitFrames(2);
      const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(res['data']), 'base64'));
    }

    async function remount(): Promise<void> {
      const kind = await evalJs<string>(`window.__mount()`);
      assert.equal(kind, 'automations.automations');
      await waitFor(`document.querySelector('[data-part="freshness"]')?.dataset.live === 'true'`);
      await waitFrames(2);
    }

    before(async () => {
      if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
      resetStore();

      server = createServer(async (req, res) => {
        const u = new URL(req.url ?? '/', 'http://127.0.0.1');
        const p = u.pathname;
        if (p === '/') {
          res.writeHead(200, { 'content-type': MIME['.html']! });
          res.end(buildHtml());
          return;
        }
        if (p === '/favicon.ico') {
          res.writeHead(204);
          res.end();
          return;
        }
        if (p === '/stores/default/api/v1/events') {
          res.writeHead(200, {
            'content-type': 'text/event-stream; charset=utf-8',
            'cache-control': 'no-cache, no-transform',
            connection: 'keep-alive',
          });
          res.write(`event: hello\ndata: ${JSON.stringify({ head_seq: headSeq, store_uid: 'cdp-store', schema_version: 1, events_floor_seq: 0 })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (p.startsWith('/stores/default/api/v1/')) {
          const chunks: Buffer[] = [];
          for await (const c of req) chunks.push(c as Buffer);
          const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}') as Record<string, unknown>;
          const send = (status: number, payload: unknown): void => {
            res.writeHead(status, {
              'content-type': MIME['.json']!,
              'cache-control': 'no-store',
              'x-imp-store-seq': String(headSeq),
            });
            res.end(JSON.stringify(payload));
          };
          if (p === '/stores/default/api/v1/query') {
            const q = (body['query'] as Record<string, unknown>) ?? {};
            const tag = String(q['tag'] ?? '');
            const reqTags = Array.isArray(q['require_tags']) ? (q['require_tags'] as string[]) : [];
            const limit = Number(q['limit'] ?? 100);
            const items = [...nodes.values()]
              .filter((n) => n.tags.includes(tag) && reqTags.every((t) => n.tags.includes(t)))
              .sort((a, b) => b.updated_at - a.updated_at)
              .slice(0, limit)
              .map((node) => ({ created_at: node.updated_at, node }));
            send(200, { result: { items, exhausted: true } });
            return;
          }
          if (p === '/stores/default/api/v1/read') {
            const rd = (body['read'] as Record<string, unknown>) ?? {};
            if ('Edges' in rd) {
              const eq = rd['Edges'] as Record<string, unknown>;
              const matched = edges.filter(
                (e) =>
                  (!eq['src'] || e.src === eq['src']) &&
                  (!eq['dst'] || e.dst === eq['dst']) &&
                  (!eq['kind'] || e.kind === eq['kind']),
              );
              send(200, { result: { Edges: matched } });
              return;
            }
            if ('Snapshot' in rd) {
              const reads = (rd['Snapshot'] as { reads: Array<{ Node?: { id: string } }> }).reads;
              const results = reads.map((r) => ({ Node: r.Node ? (nodes.get(r.Node.id) ?? null) : null }));
              send(200, { result: { Snapshot: { store_uid: 'cdp-store', schema_version: 1, seq: headSeq, events_floor_seq: 0, results } } });
              return;
            }
            if ('Node' in rd) {
              const id = (rd['Node'] as { id: string }).id;
              send(200, { result: { Node: nodes.get(id) ?? null } });
              return;
            }
          }
          if (p === '/stores/default/api/v1/commit') {
            if (delayNextCommitMs > 0) {
              const ms = delayNextCommitMs;
              delayNextCommitMs = 0;
              await new Promise((r) => setTimeout(r, ms));
            }
            if (forceNextConflict) {
              forceNextConflict = false;
              send(409, { error: 'CAS conflict: node version changed' });
              return;
            }
            const pre = Array.isArray(body['preconditions']) ? (body['preconditions'] as Array<Record<string, unknown>>) : [];
            for (const pr of pre) {
              const nv = pr['NodeVersion'] as { id: string; expected: number } | undefined;
              if (!nv) continue;
              const cur = nodes.get(nv.id)?.version ?? 0;
              if (cur !== nv.expected) {
                send(409, { error: `CAS conflict on ${nv.id}: expected ${nv.expected}, got ${cur}` });
                return;
              }
            }
            commits.push(body);
            const written: StoreNode[] = [];
            const ops = Array.isArray(body['ops']) ? (body['ops'] as Array<Record<string, unknown>>) : [];
            for (const op of ops) {
              const pn = op['PutNode'] as Record<string, unknown> | undefined;
              if (pn && typeof pn['id'] === 'string') {
                const prev = nodes.get(pn['id']);
                const next: StoreNode = {
                  id: pn['id'],
                  tags: Array.isArray(pn['tags']) ? (pn['tags'] as string[]) : [],
                  owner: typeof pn['owner'] === 'string' ? pn['owner'] : (prev?.owner ?? 'human:carol'),
                  version: (prev?.version ?? 0) + 1,
                  updated_at: NOW,
                  body: (pn['body'] as Record<string, unknown>) ?? {},
                };
                nodes.set(next.id, next);
                written.push(next);
              }
            }
            headSeq += 1;
            send(200, { nodes: written, edges: [], events: [], head_seq: headSeq, client_op_id: body['client_op_id'], deduped: false });
            for (const n of written) {
              broadcast('store_event', { seq: headSeq, kind: 'node.put', target: n.id, created_at: NOW, payload: { node: n } });
            }
            return;
          }
        }
        if (p.startsWith('/api/') || p.startsWith('/stores/')) {
          unexpectedApiPaths.push(p);
          res.writeHead(404, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ error: `unexpected route ${p}` }));
          return;
        }
        const file = resolveStatic(p);
        if (file && existsSync(file)) {
          res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
          res.end(readFileSync(file));
          return;
        }
        res.writeHead(404);
        res.end(`Not found: ${p}`);
      });

      await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
      baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

      profileDir = mkdtempSync(join(resolveTmpParent(), 'imp-auto-cdp-'));
      const proc = spawn(
        CHROME,
        [
          '--headless=new',
          '--no-sandbox',
          '--disable-gpu',
          '--disable-dev-shm-usage',
          '--no-first-run',
          '--no-default-browser-check',
          '--no-proxy-server',
          '--disable-background-networking',
          '--disable-extensions',
          '--disable-sync',
          '--disable-dbus',
          '--password-store=basic',
          '--remote-debugging-port=0',
          `--user-data-dir=${profileDir}`,
          'about:blank',
        ],
        { stdio: ['ignore', 'ignore', 'pipe'] },
      );
      chrome = proc;
      try {
        const wsUrl = await new Promise<string>((res, rej) => {
          let buf = '';
          const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 15_000);
          proc.stderr?.on('data', (d) => {
            buf += String(d);
            const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
            if (m) { clearTimeout(timer); res(m[1]!); }
          });
          proc.on('error', (err) => { clearTimeout(timer); rej(err); });
          proc.on('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited ${code}: ${buf}`)); });
        });
        const browser = await connectCdp(wsUrl);
        const created = await browser.send('Target.createTarget', { url: 'about:blank' });
        const targetId = String(created['targetId']);
        const pageWs = wsUrl.replace(/\/devtools\/browser\/.*$/, `/devtools/page/${targetId}`);
        browser.close();
        cdp = await connectCdp(pageWs);
        await cdp.send('Page.enable');
        await cdp.send('Runtime.enable');
        await setViewport(1440, 900, false);
        await cdp.send('Page.navigate', { url: baseUrl });
        await waitFor(`window.__ready === true`);
      } catch (err) {
        await stopChromeAndCleanProfile(proc, profileDir);
        chrome = null;
        profileDir = '';
        throw err;
      }
    });

    after(async () => {
      try {
        try { cdp?.close(); } catch { /* noop */ }
        for (const r of sseClients) { try { r.end(); } catch { /* noop */ } }
        sseClients.clear();
        if (server) {
          server.closeAllConnections?.();
          await new Promise<void>((res) => server!.close(() => res()));
        }
      } finally {
        if (chrome || profileDir) {
          await stopChromeAndCleanProfile(chrome, profileDir);
        }
      }
    });

    it('1. renders empty state, validates form, and creates Program-trigger & Agent-trigger automations', async () => {
      resetStore();
      await setViewport(1440, 900, false);
      await setTheme('terminal-one-dark');
      await remount();

      await waitFor(`Boolean(document.querySelector('imp-state-card[kind="empty"]'))`);
      await assertNoOverflow('empty-desktop-dark');
      await maybeShot('01-empty-desktop-dark');

      // Open create drawer & verify validation blocks empty title.
      await clickSelector('imp-button[data-action="new-automation"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'create' && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await clickSelector('imp-button[data-action="form-submit"]');
      await waitFor(`document.querySelector('.auto-form imp-callout')?.textContent?.includes('Title is required') === true`);
      assert.equal(commits.length, 0);

      // Create Program-trigger automation with nested do + one_shot + custom guardrails.
      await setControlValue('imp-input[name="title"]', 'Nightly digest check');
      await setControlValue('imp-input[name="cron_expr"]', '0 8 * * mon-fri');
      await setControlValue('imp-input[name="cron_tz"]', 'America/Los_Angeles');
      await setControlValue('imp-textarea[name="when_code"]', 'return { fire: input.count > 0, reason: "New items" };');
      await setControlValue('imp-textarea[name="do_code"]', 'return await agent.invoke({ prompt: "Summarize items", input });');
      await clickSelector('imp-switch[name="one_shot"]');
      await setControlValue('imp-input[name="cooldown_s"]', '30');
      await setControlValue('imp-input[name="max_fires_per_hour"]', '12');
      await setControlValue('imp-input[name="max_depth"]', '4');
      await clickSelector('imp-button[data-action="form-submit"]');

      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 1`);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'closed'`);
      assert.equal(commits.length, 1);
      const put1 = ((commits[0]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
      const body1 = put1['body'] as Record<string, unknown>;
      for (const k of Object.keys(body1)) assert.ok(ALLOWED_AUTOMATION_KEYS.has(k), `unexpected key ${k}`);
      assert.deepEqual(body1['source'], { kind: 'cron', expr: '0 8 * * mon-fri', tz: 'America/Los_Angeles' });
      assert.deepEqual(body1['guardrails'], {
        ignore_self_runs: true,
        one_shot: true,
        cooldown_s: 30,
        max_fires_per_hour: 12,
        max_depth: 4,
        max_consecutive_failures: 3,
      });
      assert.ok((put1['tags'] as string[]).includes('one_shot'));

      // Create Agent-trigger automation (store_event, when: agent, do: agent).
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('Created') === true`);
      await evalJs(`window.__clearToasts()`);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.state === 'closed'`);
      await clickSelector('imp-button[data-action="new-automation"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'create' && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await setControlValue('imp-input[name="title"]', 'Triage blocked tasks');
      await clickSelector('imp-select[name="source_kind"] [data-part="trigger"]');
      await waitFor(`Boolean(document.querySelector('.imp-select-option[data-value="store_event"]'))`);
      await clickSelector('.imp-select-option[data-value="store_event"]');
      await waitFor(`document.querySelector('[data-part="source-config"]')?.dataset.sourceKind === 'store_event'`);
      await setControlValue('imp-input[name="event_kind"]', 'task.updated');
      await setControlValue('imp-input[name="event_channel"]', 'ops');
      await setControlValue('imp-input[name="event_topic"]', 'blocked');

      // Switch both `when` and `do` tabs to Agent.
      await clickSelector('[data-part="when-kind-tabs"] [data-tab-id="agent"]');
      await waitFor(`Boolean(document.querySelector('imp-textarea[name="when_prompt"]'))`);
      await setControlValue('imp-textarea[name="when_prompt"]', 'Fire if the task became blocked on an external dependency.');
      await clickSelector('[data-part="do-kind-tabs"] [data-tab-id="agent"]');
      await waitFor(`Boolean(document.querySelector('imp-textarea[name="do_prompt"]'))`);
      await setControlValue('imp-textarea[name="do_prompt"]', 'Post a concise unblock checklist.');
      await evalJs(`document.querySelector('.auto-drawer').scrollTop = 0; window.__clearToasts();`);
      await new Promise((r) => setTimeout(r, 320));
      await maybeShot('02-create-drawer-desktop-dark');

      await clickSelector('imp-button[data-action="form-submit"]');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 2`);

      const put2 = ((commits[1]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
      const body2 = put2['body'] as Record<string, unknown>;
      assert.deepEqual(body2['source'], { kind: 'store_event', event_kind: 'task.updated', channel: 'ops', topic: 'blocked' });
      assert.equal((body2['when'] as Record<string, unknown>)['kind'], 'agent');
      assert.equal((body2['do'] as Record<string, unknown>)['kind'], 'agent');

      // Create in-conversation automation (conversation, optional hint + channel).
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('Created') === true`);
      await evalJs(`window.__clearToasts()`);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.state === 'closed'`);
      await clickSelector('imp-button[data-action="new-automation"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'create' && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await setControlValue('imp-input[name="title"]', 'Capture UI screenshots');
      await clickSelector('imp-select[name="source_kind"] [data-part="trigger"]');
      await waitFor(`Boolean(document.querySelector('.imp-select-option[data-value="conversation"]'))`);
      await clickSelector('.imp-select-option[data-value="conversation"]');
      await waitFor(`document.querySelector('[data-part="source-config"]')?.dataset.sourceKind === 'conversation'`);
      await setControlValue('imp-input[name="conversation_hint"]', 'When discussing a UI change');
      await setControlValue('imp-input[name="conversation_channel"]', 'design');
      await clickSelector('imp-button[data-action="form-submit"]');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 3`);

      const put3 = ((commits[2]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
      const body3 = put3['body'] as Record<string, unknown>;
      assert.deepEqual(body3['source'], {
        kind: 'conversation',
        hint: 'When discussing a UI change',
        channel: 'design',
      });
      assert.ok((put3['tags'] as string[]).includes('source:conversation'));

      const rowModes = await evalJs<Array<{ title: string; sourceKind: string; sourceBadge: string; when: string; doMode: string; oneShot: boolean }>>(`
        Array.from(document.querySelectorAll('[data-part="automation-row"]')).map((r) => ({
          title: r.querySelector('.auto-row-title').textContent,
          sourceKind: r.dataset.sourceKind,
          sourceBadge: r.querySelector('[data-part="source-badge"]')?.textContent?.trim() ?? '',
          when: r.dataset.whenKind,
          doMode: r.dataset.doMode,
          oneShot: Boolean(r.querySelector('[data-part="one-shot-badge"]')),
        }))
      `);
      assert.ok(rowModes.some((r) => r.title === 'Nightly digest check' && r.when === 'program' && r.doMode === 'nested' && r.oneShot));
      assert.ok(rowModes.some((r) => r.title === 'Triage blocked tasks' && r.when === 'agent' && r.doMode === 'agent' && !r.oneShot));
      assert.ok(rowModes.some((r) => r.title === 'Capture UI screenshots' && r.sourceKind === 'conversation' && r.sourceBadge === 'Conversation' && r.when === 'program'));

      // Re-open Edit drawer on the conversation rule to confirm hint/channel round-trip.
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.state === 'closed'`);
      await evalJs(`window.__clearToasts()`);
      await maybeShot('02a-conversation-list-desktop-dark');
      await clickSelector('[data-source-kind="conversation"] imp-button[data-action="edit"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'edit' && document.querySelector('[data-part="source-config"]')?.dataset.sourceKind === 'conversation'`);
      const editVals = await evalJs<{ hint: string; channel: string }>(`({
        hint: document.querySelector('imp-input[name="conversation_hint"]')?.value ?? '',
        channel: document.querySelector('imp-input[name="conversation_channel"]')?.value ?? '',
      })`);
      assert.deepEqual(editVals, { hint: 'When discussing a UI change', channel: 'design' });
      await evalJs(`document.querySelector('.auto-drawer').scrollTop = 0; window.__clearToasts();`);
      await new Promise((r) => setTimeout(r, 200));
      await maybeShot('02b-conversation-drawer-desktop-dark');
    });

    it('2. inspects edge-backed run history (skipped + backoff, fired + nested trace, failed, self-run) and triggers Run now', async () => {
      resetStore(makeRichFixtures());
      await setViewport(1440, 900, false);
      await setTheme('terminal-one-dark');
      await remount();

      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 5`);
      const maxRowH = await evalJs<number>(`
        Math.max(...Array.from(document.querySelectorAll('[data-part="automation-row"]')).map((r) => r.getBoundingClientRect().height))
      `);
      assert.ok(maxRowH <= 40.5, `expected desktop row height <= 40px, got ${maxRowH}px`);
      await assertNoOverflow('list-desktop-dark');
      await maybeShot('03-list-desktop-dark');

      await setTheme('default');
      await assertNoOverflow('list-desktop-light');
      await maybeShot('04-list-desktop-light');

      // Open release-watch run history drawer.
      await setTheme('terminal-one-dark');
      await clickSelector('[data-automation-id="release-watch"] [data-action="open-history"]');
      await waitFor(`document.querySelectorAll('[data-part="run-card"]').length === 4 && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await assertNoOverflow('history-drawer-desktop-dark');

      const inspect = await evalJs<{
        order: string[];
        skippedReason: string;
        skippedBackoff: string;
        skippedHasOutput: boolean;
        firedOutput: string;
        firedTraceId: string;
        firedDuration: string;
        firedEvidence: string;
        traceDepths: Array<{ id: string; depth: string }>;
        failedError: string;
        selfReason: string;
      }>(`(() => {
        const cards = Array.from(document.querySelectorAll('[data-part="run-card"]'));
        const sk = document.querySelector('[data-run-id="run-skipped-1"]');
        const fi = document.querySelector('[data-run-id="run-fired-1"]');
        const fa = document.querySelector('[data-run-id="run-failed-1"]');
        const se = document.querySelector('[data-run-id="run-self-1"]');
        return {
          order: cards.map((c) => c.dataset.runId),
          skippedReason: sk.querySelector('[data-field="when-reason"]')?.textContent ?? '',
          skippedBackoff: sk.querySelector('[data-field="next-check-after-s"]')?.textContent ?? '',
          skippedHasOutput: Boolean(sk.querySelector('[data-field="do-output"]')),
          firedOutput: fi.querySelector('[data-field="do-output"]')?.textContent ?? '',
          firedTraceId: fi.querySelector('[data-field="trace-id"]')?.textContent ?? '',
          firedDuration: fi.querySelector('[data-field="duration-ms"]')?.textContent ?? '',
          firedEvidence: fi.querySelector('[data-field="evidence-blobs"]')?.textContent ?? '',
          traceDepths: Array.from(fi.querySelectorAll('[data-part="trace-node"]')).map((n) => ({ id: n.dataset.runId, depth: n.dataset.depth })),
          failedError: fa.querySelector('[data-part="call-error"]')?.textContent ?? '',
          selfReason: se.querySelector('[data-field="when-reason"]')?.textContent ?? '',
        };
      })()`);

      assert.deepEqual(inspect.order, ['run-skipped-1', 'run-fired-1', 'run-failed-1', 'run-self-1']);
      assert.equal(inspect.skippedReason, 'Build is still processing; no state change.');
      assert.match(inspect.skippedBackoff, /300s/);
      assert.equal(inspect.skippedHasOutput, false);
      assert.match(inspect.firedOutput, /flaky_retry_queued/);
      assert.equal(inspect.firedTraceId, 'trace-rel-003');
      assert.ok(inspect.firedDuration.length > 0);
      assert.match(inspect.firedEvidence, /9f86d081884c7d65/);
      assert.deepEqual(inspect.traceDepths, [
        { id: 'hop-prog-1', depth: '0' },
        { id: 'hop-agent-2', depth: '1' },
        { id: 'hop-prog-3', depth: '2' },
      ]);
      assert.match(inspect.failedError, /capability_escalation/);
      assert.match(inspect.failedError, /shell\.exec/);
      assert.match(inspect.selfReason, /ignore_self_runs/);

      await maybeShot('05-history-drawer-desktop-dark');
      await setTheme('default');
      await maybeShot('06-history-drawer-desktop-light');

      // Trigger Run now -> canonical automation.run_now agent_command via /stores/default/api/v1/commit.
      await clickSelector('imp-button[data-action="drawer-run-now"]');
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('Run queued') === true`);
      const cmdCommit = commits.at(-1)!;
      const cmdPut = ((cmdCommit['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as Record<string, unknown>;
      assert.equal((cmdPut['body'] as Record<string, unknown>)['op'], 'automation.run_now');
      assert.equal((cmdPut['body'] as Record<string, unknown>)['door'], 'two_way');
      assert.deepEqual((cmdPut['body'] as Record<string, unknown>)['params'], {
        id: 'release-watch',
        event: {},
        skip_when: false,
      });

      // Escape closes drawer.
      await pressKey(cdp, 'Escape', 'Escape', 27);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'closed' && document.querySelector('.auto-drawer')?.dataset.state === 'closed'`);
    });

    it('3. syncs live Store SSE mutations (create, modify, pause, new run, delete) without clobbering active edit draft', async () => {
      resetStore(makeRichFixtures());
      await setViewport(1440, 900, false);
      await setTheme('terminal-one-dark');
      await remount();

      // External create (simulating Chat automation.create).
      externalPutNode({
        id: 'automation:default:chat-added',
        tags: ['automation', 'tenant:default', 'source:manual', 'status:enabled'],
        owner: 'agent:chat',
        version: 1,
        updated_at: NOW,
        body: {
          id: 'chat-added',
          title: 'Created from Chat',
          enabled: true,
          source: { kind: 'manual' },
          when: { kind: 'agent', prompt: 'Check', allowed_tools: [] },
          do: { kind: 'program', code: 'return 1;', allowed_tools: [] },
          guardrails: { ignore_self_runs: true, one_shot: false, cooldown_s: 0, max_fires_per_hour: 60, max_depth: 2, max_consecutive_failures: 3 },
          allowed_tools: [],
          timeout_s: 60,
          consecutive_failures: 0,
          created_at_ms: NOW,
          updated_at_ms: NOW,
        },
      });
      await waitFor(`document.querySelector('[data-automation-id="chat-added"] .auto-row-title')?.textContent === 'Created from Chat'`);

      // Open Edit drawer on manual-smoke and type an unsaved draft; external SSE update must NOT clobber it.
      await clickSelector('[data-automation-id="manual-smoke"] imp-button[data-action="edit"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'edit' && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await setControlValue('imp-input[name="title"]', 'Unsaved local draft');

      // External modify + pause on chat-added.
      const chatNode = structuredClone(nodes.get('automation:default:chat-added')!);
      chatNode.version = 2;
      chatNode.tags = ['automation', 'tenant:default', 'source:manual', 'status:paused'];
      chatNode.body['title'] = 'Renamed & paused by Chat';
      chatNode.body['enabled'] = false;
      externalPutNode(chatNode);
      await waitFor(`document.querySelector('[data-automation-id="chat-added"]')?.dataset.enabled === 'false'`);
      const chatTitle = await evalJs<string>(`document.querySelector('[data-automation-id="chat-added"] .auto-row-title').textContent`);
      assert.equal(chatTitle, 'Renamed & paused by Chat');
      const draftVal = await evalJs<string>(`document.querySelector('imp-input[name="title"] input').value`);
      assert.equal(draftVal, 'Unsaved local draft');

      // CAS 409 on edit preserves draft and shows conflict banner.
      forceNextConflict = true;
      await clickSelector('imp-button[data-action="form-submit"]');
      await waitFor(`document.querySelector('.auto-form imp-callout')?.textContent?.includes('changed elsewhere') === true`);
      assert.equal(await evalJs<string>(`document.querySelector('imp-input[name="title"] input').value`), 'Unsaved local draft');
      await pressKey(cdp, 'Escape', 'Escape', 27);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'closed' && document.querySelector('.auto-drawer')?.dataset.state === 'closed'`);

      // Open chat-added history, push a new run over SSE, then externally tombstone-delete it.
      await clickSelector('[data-automation-id="chat-added"] [data-action="open-history"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'history' && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      const newRun: StoreNode = {
        id: 'automation_run:chat-added:run-live-1',
        tags: ['automation_run', 'automation:chat-added', 'when:fired', 'status:succeeded'],
        owner: 'agent:cron',
        version: 1,
        updated_at: NOW,
        body: {
          run_id: 'run-live-1',
          automation_id: 'chat-added',
          trace_id: 'trace-live-1',
          source_kind: 'manual',
          started_at_ms: NOW - 10,
          finished_at_ms: NOW,
          duration_ms: 10,
          when_decision: 'fired',
          when_verdict: { fire: true, reason: 'Live SSE run' },
          do_status: 'succeeded',
          do_output: { live: true },
          evidence_blobs: [],
          usage: { tokens: 5, cost_micros: 0, steps: 1, agents: 0, repairs: 0 },
          children: [],
          disabled_after_run: false,
        },
      };
      edges.push({ src: chatNode.id, dst: `node:${newRun.id}`, kind: 'automation.run', created_at: NOW });
      externalPutNode(newRun);
      await waitFor(`Boolean(document.querySelector('[data-run-id="run-live-1"]'))`);

      // External tombstone delete closes the open history drawer and removes the row.
      const dead = structuredClone(chatNode);
      dead.version = 3;
      dead.tags = ['automation', 'tenant:default', 'source:manual', 'status:deleted'];
      externalPutNode(dead);
      await waitFor(`!document.querySelector('[data-automation-id="chat-added"]')`);
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'closed'`);
    });

    it('4. filters, pauses/resumes optimistically (with 409 rollback), and deletes via <imp-confirm-gate>', async () => {
      resetStore(makeRichFixtures());
      await setViewport(1440, 900, false);
      await setTheme('terminal-one-dark');
      await remount();

      // Status chip + search filter.
      await clickSelector('imp-chip[data-status="paused"]');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 1`);
      await clickSelector('imp-chip[data-status="all"]');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 5`);
      await setControlValue('imp-filter-box.auto-filter', 'webhook');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 1`);
      await setControlValue('imp-filter-box.auto-filter', 'zzz-no-match');
      await waitFor(`Boolean(document.querySelector('imp-button[data-action="clear-filters"]'))`);
      await clickSelector('imp-button[data-action="clear-filters"]');
      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 5`);

      // Resume paused rule clears consecutive_failures & next_check_at_ms.
      await clickSelector('[data-automation-id="ci-webhook-once"] imp-button[data-action="toggle-enabled"]');
      await waitFor(`document.querySelector('[data-automation-id="ci-webhook-once"]')?.dataset.enabled === 'true'`);
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('Resumed') === true`);
      const resumedNode = nodes.get('automation:default:ci-webhook-once')!;
      assert.equal(resumedNode.body['enabled'], true);
      assert.equal(resumedNode.body['consecutive_failures'], 0);
      assert.equal('next_check_at_ms' in resumedNode.body, false);

      // Pause with delayed 409: flips optimistically, then rolls back with error toast.
      await evalJs(`window.__clearToasts()`);
      delayNextCommitMs = 150;
      forceNextConflict = true;
      await clickSelector('[data-automation-id="manual-smoke"] imp-button[data-action="toggle-enabled"]');
      await waitFor(`document.querySelector('[data-automation-id="manual-smoke"]')?.dataset.enabled === 'false'`);
      await waitFor(`document.querySelector('[data-automation-id="manual-smoke"]')?.dataset.enabled === 'true'`);
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('changed elsewhere') === true`);

      // Pause succeeds.
      await evalJs(`window.__clearToasts()`);
      await clickSelector('[data-automation-id="manual-smoke"] imp-button[data-action="toggle-enabled"]');
      await waitFor(`document.querySelector('imp-toast')?.textContent?.includes('Paused') === true`);
      assert.equal(nodes.get('automation:default:manual-smoke')!.body['enabled'], false);

      // Delete gated by <imp-confirm-gate>: cancel keeps, confirm tombstones & retains runs.
      await clickSelector('[data-automation-id="deploy-classifier"] imp-button[data-action="delete"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate button[data-part="cancel"]'))`);
      await clickSelector('imp-confirm-gate button[data-part="cancel"]');
      await waitFor(`!document.querySelector('imp-confirm-gate[open]')`);
      assert.ok(await evalJs<boolean>(`Boolean(document.querySelector('[data-automation-id="deploy-classifier"]'))`));

      await clickSelector('[data-automation-id="deploy-classifier"] imp-button[data-action="delete"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate button[data-part="confirm"]'))`);
      await clickSelector('imp-confirm-gate button[data-part="confirm"]');
      await waitFor(`!document.querySelector('[data-automation-id="deploy-classifier"]')`);
      assert.ok(nodes.get('automation:default:deploy-classifier')!.tags.includes('status:deleted'));
      assert.ok(nodes.has('automation_run:deploy-classifier:run-dep-1'), 'historical run node retained');
    });

    it('5. renders cleanly on mobile 390x844 (dark + light) with zero overflow, zero errors, and zero BFF hits', async () => {
      resetStore(makeRichFixtures());
      await setViewport(390, 844, true);
      await setTheme('terminal-one-dark');
      await remount();

      await waitFor(`document.querySelectorAll('[data-part="automation-row"]').length === 5`);
      const maxMobileRowH = await evalJs<number>(`
        Math.max(...Array.from(document.querySelectorAll('[data-part="automation-row"]')).map((r) => r.getBoundingClientRect().height))
      `);
      assert.ok(maxMobileRowH <= 56.5, `expected mobile row height <= 56px, got ${maxMobileRowH}px`);
      await assertNoOverflow('list-mobile-dark');
      await maybeShot('07-list-mobile-dark');

      await setTheme('default');
      await assertNoOverflow('list-mobile-light');
      await maybeShot('08-list-mobile-light');

      // Open history drawer on mobile & verify all 4 actions + zero overflow.
      await setTheme('terminal-one-dark');
      await clickSelector('[data-automation-id="release-watch"] [data-action="open-history"]');
      await waitFor(`document.querySelectorAll('[data-part="run-card"]').length === 4 && document.querySelector('.auto-drawer')?.dataset.state === 'open'`);
      await assertNoOverflow('history-drawer-mobile-dark');
      const hasAllActions = await evalJs<boolean>(`
        ['drawer-run-now', 'drawer-toggle', 'drawer-edit', 'drawer-delete'].every((a) => {
          const el = document.querySelector('imp-button[data-action="' + a + '"]');
          return el && el.getBoundingClientRect().width > 0;
        })
      `);
      assert.equal(hasAllActions, true);
      await maybeShot('09-history-drawer-mobile-dark');

      // Switch to edit form on mobile & verify zero overflow.
      await clickSelector('imp-button[data-action="drawer-edit"]');
      await waitFor(`document.querySelector('.auto-drawer')?.dataset.mode === 'edit'`);
      await assertNoOverflow('edit-drawer-mobile-dark');

      const winErrors = await evalJs<string[]>(`window.__errors`);
      const consoleErrors = await evalJs<string[]>(`window.__consoleErrors`);
      assert.deepEqual(winErrors, [], `window errors: ${winErrors.join('; ')}`);
      assert.deepEqual(consoleErrors, [], `console errors: ${consoleErrors.join('; ')}`);
      assert.deepEqual(unexpectedApiPaths, [], `unexpected non-Direct-Store API paths: ${unexpectedApiPaths.join(', ')}`);
    });
  },
);
