// Headless Chrome CDP tests for Flywheel dashboard (`plugins/flywheel/ui`):
// 5-tile Pipeline Status hero at top, synced queueing-pressure + throughput `<imp-plot>` charts,
// executor/source/window URL deep-linking & filter round-trip, By-Stage/By-Executor pressure toggle,
// partial-hour x2 scaling, funnel per-executor breakdown, batch-tier mix, circuit-open & empty states,
// 7-slot primary nav + 99+ badge non-overlap across 4 viewports and light/dark themes.
import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const FW_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(FW_UI, '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

const MIME: Readonly<Record<string, string>> = Object.freeze({
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
});

function findChromeBin(): string | null {
  const candidates = [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ].filter((v): v is string => Boolean(v && v.length > 0));
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const CHROME = findChromeBin();

function resolveAssetPath(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean === '/theme/theme.css') return resolve(REPO_ROOT, 'ui/dist/theme.css');
  if (clean.startsWith('/core/transports/')) {
    return resolve(REPO_ROOT, 'ui/core/transports/dist', `${clean.slice('/core/transports/'.length).replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'ui/core/dist', `${clean.slice('/core/'.length).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice('/components/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'ui/components', rest);
    return resolve(REPO_ROOT, 'ui/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice('/theme/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'ui/theme', rest);
    return resolve(REPO_ROOT, 'ui/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice('/workbench/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'plugins/workbench/ui', rest);
    return resolve(REPO_ROOT, 'plugins/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/plugin-assets/flywheel/test123/')) {
    const rest = clean.slice('/plugin-assets/flywheel/test123/'.length);
    return resolve(REPO_ROOT, 'plugins/flywheel', rest);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice('/tasks/'.length);
    return resolve(REPO_ROOT, 'plugins/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/flywheel/')) {
    const rest = clean.slice('/flywheel/'.length);
    if (rest.endsWith('.css')) return resolve(REPO_ROOT, 'plugins/flywheel/ui', rest);
    return resolve(REPO_ROOT, 'plugins/flywheel/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

function makeMockDashboard(
  windowId: string,
  executor: string,
  source: string,
  scenario: string,
  pendingTriageCount = 2,
) {
  const now = 1_700_000_000_000;
  const bucketMs = 3_600_000;
  if (scenario === 'empty' || scenario === 'no_sources') {
    const noChoices = scenario === 'no_sources';
    return {
      window: windowId,
      executor,
      source,
      now_ms: now,
      compute_ms: 2,
      executors: noChoices ? [] : [
        { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', active_count: 0, landed_count: 0, changes_per_hr: 0, available: true, updated_at_ms: now - 5_000, stale: false },
      ],
      sources: noChoices ? [] : [
        { id: 'store_channel', label: 'Store channel', kind: 'store_channel', active_count: 0, landed_count: 0 },
      ],
      summary: {
        active_wip: 0,
        queued: 0,
        todo_count: 0,
        blocked_count: 0,
        working: 0,
        in_review: 0,
        in_flight: 0,
        workers_active: 0,
        workers_max: 6,
        reviewers_active: 0,
        approved: 0,
        submitted: 0,
        promoting_refs: '',
        landed_in_window: 0,
        landed_today: 0,
        landed_last_1h: 0,
        changes_per_hr: 0,
        rolling_changes_per_hr: 0,
        pending_triage_count: 0,
        bottleneck_stage: 'none',
        bottleneck_reason: '',
        median_cycle_ms: null,
        p90_cycle_ms: null,
      },
      stages: [
        { id: 'queued', label: 'Queued', is_active: true, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
        { id: 'working', label: 'Working', is_active: true, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
        { id: 'in_review', label: 'In Review', is_active: true, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
        { id: 'approved', label: 'Approved', is_active: true, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
        { id: 'submitted', label: 'Submitted', is_active: true, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
        { id: 'landed', label: 'Landed', is_active: false, count: 0, by_executor: {}, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
      ],
      pressure_series: { bucket_ms: bucketMs, buckets: [] },
      throughput_series: { bucket_ms: bucketMs, buckets: [] },
      lane_health: {
        submit_lane: { state: 'idle', queued: 0, active: 0 },
        promote_lane: { state: 'idle', promoting: 0, last_promoted_rev: null },
        circuit_breaker: { state: 'closed', parked_count: 0 },
      },
      items: [],
    };
  }
  const mult = executor === 'alpha' ? 1 : executor === 'impromptu' ? 2 : 3;
  const circuitOpen = scenario === 'circuit_open';
  const manySources = scenario === 'many_sources' || scenario === 'many_sources_single_exec';
  return {
    window: windowId,
    executor,
    source,
    now_ms: now,
    compute_ms: 4,
    executors: scenario === 'many_sources_single_exec'
      ? [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', active_count: 36, landed_count: 158, changes_per_hr: 5.7, available: true, updated_at_ms: now - 10_000, stale: false },
        ]
      : [
          { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', active_count: 6, landed_count: 14, changes_per_hr: 2.3, available: true, updated_at_ms: now - 10_000, stale: false },
          { id: 'alpha', label: 'Alpha', kind: 'alpha', active_count: 3, landed_count: 7, changes_per_hr: 1.1, available: true, updated_at_ms: now - 420_000, stale: true },
        ],
    sources: manySources
      ? [
          { id: 'external_patches', label: 'External Patches', kind: 'command', active_count: 0, landed_count: 0 },
          { id: 'feedback', label: 'Feedback', kind: 'store_channel', active_count: 5, landed_count: 31 },
          { id: 'github_issues', label: 'GitHub Issues', kind: 'github_issues', active_count: 0, landed_count: 0 },
          { id: 'github_prs', label: 'GitHub PRs', kind: 'github_prs', active_count: 0, landed_count: 0 },
          { id: 'imp::flywheel', label: 'imp::flywheel', kind: 'store', active_count: 32, landed_count: 126 },
          { id: 'shift_left', label: 'Shift Left', kind: 'store', active_count: 0, landed_count: 1 },
          { id: 'long_src', label: 'Upstream Community Integration Queue Feed', kind: 'command', active_count: 0, landed_count: 0 },
        ]
      : [
          { id: 'store_channel', label: 'Store channel', kind: 'store_channel', active_count: 5, landed_count: 12 },
          { id: 'github', label: 'GitHub', kind: 'github', active_count: 4, landed_count: 9 },
        ],
    summary: {
      active_wip: 3 * mult,
      queued: mult,
      todo_count: mult,
      blocked_count: 0,
      working: mult,
      in_review: 1,
      in_flight: mult + 1,
      workers_active: mult,
      workers_max: 6,
      reviewers_active: 1,
      approved: executor === 'alpha' ? 1 : 2,
      submitted: 1,
      promoting_refs: 'rev-42',
      landed_in_window: 7 * mult,
      landed_today: 7 * mult,
      landed_last_1h: 2,
      changes_per_hr: 1.2 * mult,
      rolling_changes_per_hr: 1.5 * mult,
      pending_triage_count: pendingTriageCount,
      bottleneck_stage: 'approved',
      bottleneck_reason: '2 approved awaiting submit/promote',
      median_cycle_ms: 1_260_000,
      p90_cycle_ms: 2_820_000,
    },
    stages: [
      { id: 'queued', label: 'Queued', is_active: true, count: mult, by_executor: { impromptu: 2, alpha: 1 }, median_dwell_ms: 180_000, p90_dwell_ms: 420_000, oldest_age_ms: 420_000, oldest_item_id: 't-1', is_bottleneck: false },
      { id: 'working', label: 'Working', is_active: true, count: mult, by_executor: { impromptu: 2, alpha: 1 }, median_dwell_ms: 600_000, p90_dwell_ms: 1_200_000, oldest_age_ms: 1_200_000, oldest_item_id: 't-2', is_bottleneck: false },
      { id: 'in_review', label: 'In Review', is_active: true, count: 1, by_executor: { impromptu: 1 }, median_dwell_ms: 300_000, p90_dwell_ms: 540_000, oldest_age_ms: 540_000, oldest_item_id: 't-3', is_bottleneck: false },
      { id: 'approved', label: 'Approved', is_active: true, count: 2, by_executor: { impromptu: 1, alpha: 1 }, median_dwell_ms: 720_000, p90_dwell_ms: 1_440_000, oldest_age_ms: 1_440_000, oldest_item_id: 't-4', is_bottleneck: true },
      { id: 'submitted', label: 'Submitted', is_active: true, count: 1, by_executor: { impromptu: 1 }, median_dwell_ms: 120_000, p90_dwell_ms: 240_000, oldest_age_ms: 240_000, oldest_item_id: 't-5', is_bottleneck: false },
      { id: 'landed', label: 'Landed', is_active: false, count: 7 * mult, by_executor: { impromptu: 14, alpha: 7 }, median_dwell_ms: 1_260_000, p90_dwell_ms: 2_820_000, oldest_age_ms: 3_600_000, oldest_item_id: 't-6', is_bottleneck: false },
    ],
    pressure_series: {
      bucket_ms: bucketMs,
      buckets: [0, 1, 2, 3].map((i) => ({
        ts_ms: now - (3 - i) * bucketMs,
        label: `T-${3 - i}h`,
        by_stage: { queued: 1, working: mult, in_review: 1, approved: i === 3 ? 2 : 1, submitted: 1 },
        by_executor: { impromptu: mult, alpha: 2 },
        total: 3 + mult + (i === 3 ? 1 : 0),
      })),
    },
    throughput_series: {
      bucket_ms: bucketMs,
      buckets: [0, 1, 2, 3].map((i) => ({
        ts_ms: now - (3 - i) * bucketMs,
        label: `T-${3 - i}h`,
        partial: i === 3,
        elapsed_fraction: i === 3 ? 0.5 : 1,
        total: mult,
        rate_per_hr: i === 3 ? mult * 2 : mult,
        rolling_avg_per_hr: 1.5 * mult,
        by_executor: { impromptu: mult, alpha: 1 },
        by_tier: { docs: 1, ui: i === 0 ? 1 : 0, binary: i === 1 ? 1 : 0 },
      })),
    },
    lane_health: {
      submit_lane: { state: circuitOpen ? 'paused' : 'draining', queued: 2, active: 1 },
      promote_lane: { state: 'promoting', promoting: 1, last_promoted_rev: 105000000 },
      circuit_breaker: { state: circuitOpen ? 'open' : 'closed', parked_count: circuitOpen ? 3 : 0 },
    },
    items: [
      {
        id: 'task-6488',
        title: 'Build Flywheel dashboard view',
        executor_id: 'impromptu',
        executor_label: 'Impromptu',
        source_id: 'store_channel',
        source_label: 'Store channel',
        stage: 'working',
        stage_label: 'Working',
        is_active: true,
        raw_status: 'in_progress',
        priority: 1,
        stage_age_ms: 420_000,
        total_age_ms: 900_000,
        batch_tier: 'T1-ui',
        change_ref: '105000001',
        url: '/?view=tasks&task=task-6488',
      },
      {
        id: 'task-6490',
        title: 'Verify backend batch tier',
        executor_id: 'alpha',
        executor_label: 'Alpha',
        source_id: 'github',
        source_label: 'GitHub',
        stage: 'landed',
        stage_label: 'Landed',
        is_active: false,
        raw_status: 'done',
        priority: 2,
        stage_age_ms: 120_000,
        total_age_ms: 600_000,
        batch_tier: 'T2-backend',
        change_ref: '105000002',
        url: '/?view=tasks&task=task-6490',
      },
    ],
  };
}

function makeMockTriageItems() {
  const now = 1_700_000_000_000;
  return [
    {
      binding_id: 'fw-bind-pr-42',
      source_name: 'github',
      source_label: 'GitHub',
      source_item_id: 'org/repo#42',
      dedup_key: 'github:org/repo#42',
      item_kind: 'pull_request',
      kind_badge: 'github_pr',
      kind_label: 'PR',
      author: 'external-contrib',
      trusted_author: false,
      title: 'Fix race in flywheel triage sync',
      body: 'Adds CAS check when promoting bindings.',
      body_preview: 'Adds CAS check when promoting bindings.',
      url: 'https://github.com/org/repo/pull/42',
      labels: ['bug', 'flywheel'],
      file_scopes: ['plugins/flywheel/src/triage.rs'],
      priority: 1,
      revision_fingerprint: 'pr:42:sha-abc1234',
      head_sha: 'abc1234def56789012345678901234567890abcd',
      snapshot_id: null,
      triage_status: 'pending',
      re_triage_reason: 'revision_changed',
      prior_revision: 'pr:42:sha-0000000',
      triaged_by: null,
      triaged_at: null,
      accepted_revision: null,
      reason: null,
      defer_until_ms: null,
      executor_name: 'impromptu',
      execution_id: null,
      execution_url: null,
      execution_phase: 'none',
      triage_audit: [],
      created_at_ms: now - 300_000,
      updated_at_ms: now - 60_000,
    },
    {
      binding_id: 'fw-bind-issue-9',
      source_name: 'github',
      source_label: 'GitHub',
      source_item_id: 'org/repo#9',
      dedup_key: 'github:org/repo#9',
      item_kind: 'issue',
      kind_badge: 'github_issue',
      kind_label: 'Issue',
      author: 'alice',
      trusted_author: true,
      title: 'Audit XSS URL filtering in triage card',
      body: 'Verify javascript: links never render as anchors.',
      body_preview: 'Verify javascript: links never render as anchors.',
      url: 'javascript:alert(1)',
      labels: ['security'],
      file_scopes: ['plugins/flywheel/ui/index.ts'],
      priority: 0,
      revision_fingerprint: 'issue:9:rev-1',
      head_sha: null,
      snapshot_id: null,
      triage_status: 'pending',
      re_triage_reason: null,
      prior_revision: null,
      triaged_by: null,
      triaged_at: null,
      accepted_revision: null,
      reason: null,
      defer_until_ms: null,
      executor_name: null,
      execution_id: null,
      execution_url: null,
      execution_phase: 'none',
      triage_audit: [],
      created_at_ms: now - 600_000,
      updated_at_ms: now - 120_000,
    },
    {
      binding_id: 'fw-bind-patch-105',
      source_name: 'patch_stack',
      source_label: 'Patch Stack',
      source_item_id: 'rev-105000001',
      dedup_key: 'patch_stack:rev-105000001',
      item_kind: 'inbound_cl',
      kind_badge: 'inbound_cl',
      kind_label: 'Patch',
      author: 'alice',
      trusted_author: true,
      title: 'Accepted patch for triage backend',
      body: 'Pre-accepted binding.',
      body_preview: 'Pre-accepted binding.',
      url: null,
      labels: ['patch'],
      file_scopes: [],
      priority: 2,
      revision_fingerprint: 'patch:105000001:snap-1',
      head_sha: null,
      snapshot_id: 'snap-1',
      triage_status: 'accepted',
      re_triage_reason: null,
      prior_revision: null,
      triaged_by: 'alice',
      triaged_at: now - 900_000,
      accepted_revision: 'patch:105000001:snap-1',
      reason: 'Ready',
      defer_until_ms: null,
      executor_name: 'impromptu',
      execution_id: 'task-999',
      execution_url: '/?view=tasks&task=task-999',
      execution_phase: 'working',
      triage_audit: [{ action: 'accept', actor: 'alice', at_ms: now - 900_000, revision: 'patch:105000001:snap-1', executor: 'impromptu', note: 'Ready' }],
      created_at_ms: now - 1_200_000,
      updated_at_ms: now - 900_000,
    },
  ];
}

const HARNESS_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <title>Flywheel Dashboard CDP</title>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/core/",
      "@imp/components/": "/components/",
      "@imp/theme": "/theme/index.js",
      "@imp/theme/": "/theme/"
    }
  }
  </script>
  <link rel="stylesheet" href="/theme/theme.css" />
  <link rel="stylesheet" href="/workbench/shell.css" />
  <link rel="stylesheet" href="/workbench/topbar.css" />
  <link rel="stylesheet" href="/workbench/bottombar.css" />
  <link rel="stylesheet" href="/workbench/omnibox.css" />
  <link rel="stylesheet" href="/workbench/settings.css" />
  <link rel="stylesheet" href="/workbench/feedback.css" />
  <link rel="stylesheet" href="/flywheel/flywheel.css" />
  <link rel="stylesheet" href="/components/shell.css" />
  <link rel="stylesheet" href="/components/pane.css" />
  <link rel="stylesheet" href="/components/split.css" />
  <link rel="stylesheet" href="/components/tabs.css" />
  <link rel="stylesheet" href="/components/button.css" />
  <link rel="stylesheet" href="/components/badge.css" />
  <link rel="stylesheet" href="/components/icon.css" />
  <link rel="stylesheet" href="/components/plot.css" />
  <link rel="stylesheet" href="/components/popover.css" />
  <link rel="stylesheet" href="/components/select.css" />
  <link rel="stylesheet" href="/components/state_card.css" />
  <style>
    html, body { margin: 0; padding: 0; height: 100%; overflow: hidden; }
    #app { height: 100%; }
  </style>
</head>
<body>
  <div id="app"></div>
  <script type="module">
    window.__fwCdpErrors = [];
    window.addEventListener('error', (e) => window.__fwCdpErrors.push('err:' + e.message));
    window.addEventListener('unhandledrejection', (e) => window.__fwCdpErrors.push('rej:' + String(e.reason)));
    import * as clientMod from '/core/client.js';
    import * as reactiveMod from '/core/reactive.js';
    import * as themeMod from '/theme/theme.js';
    import * as wb from '/workbench/shell.js';
    import * as tasksPlugin from '/tasks/index.js';

    themeMod.bootstrapTheme();
    const root = document.getElementById('app');
    const client = clientMod.createImpClient({ baseUrl: location.origin, mode: 'cookie' });
    const agentsInd = reactiveMod.signal({ tone: 'accent', count: 120, cap: 99, tooltip: 'Agents', ariaLabel: 'Agents' });
    const quotaInd = reactiveMod.signal({ tone: 'ok', tooltip: 'Quota', ariaLabel: 'Quota' });
    const mounted = wb.mountWorkbench(root, {
      client,
      connectEvents: false,
      loadPlugins: true,
      initialPlugins: [
        {
          plugin: 'swarm',
          chrome: [{
            id: 'swarm.agents_pet',
            plugin: 'swarm',
            region: 'bottom-nav',
            order: 40,
            icon: 'bot',
            ariaLabel: 'Agents',
            action: { kind: 'view', viewId: 'agents' },
            indicator: agentsInd,
          }],
        },
        {
          plugin: 'models',
          chrome: [{
            id: 'models.quota_pill',
            plugin: 'models',
            region: 'bottom-nav',
            order: 50,
            icon: 'gauge',
            ariaLabel: 'Quota',
            action: { kind: 'view', viewId: 'quota' },
            indicator: quotaInd,
          }],
        },
      ],
    });
    const tasksHandle = tasksPlugin.createTasksNavPlugin(mounted, { pollOnSeq: false });
    tasksHandle.watcher.setSummary(tasksPlugin.parseTasksSummaryPayload({
      count: 140,
      hidden: false,
      preset: 'needs_decision',
      tone: 'warn',
      cap: 99,
      waiting_on_you: 140,
      active: 0,
      total: 140,
    }));
    const viewsEl = document.getElementById('views');
    viewsEl?.dispatchEvent(new CustomEvent(wb.WORKBENCH_VIEW_UNREAD_EVENT, {
      bubbles: true,
      detail: { view: 'chat', count: 140 },
    }));
    window.__fwCdp = { mounted, themeMod };
  </script>
</body>
</html>`;

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  close(): Promise<void>;
}

async function openCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((resolveReady, rejectReady) => {
    ws.addEventListener('open', () => resolveReady(), { once: true });
    ws.addEventListener('error', (e) => rejectReady(e), { once: true });
  });
  let seq = 1;
  const inflight = new Map<number, { resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
    if (typeof msg.id === 'number') {
      const h = inflight.get(msg.id);
      if (h) {
        inflight.delete(msg.id);
        if (msg.error) h.reject(new Error(msg.error.message));
        else h.resolve(msg.result ?? {});
      }
    }
  });
  return {
    send(method, params) {
      const id = seq++;
      return new Promise((resolveSend, rejectSend) => {
        inflight.set(id, { resolve: resolveSend, reject: rejectSend });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    async close() {
      ws.close();
    },
  };
}

async function evalJs<T = unknown>(cdp: CdpSession, expr: string): Promise<T> {
  const out = await cdp.send('Runtime.evaluate', {
    expression: `(() => { ${expr} })()`,
    returnByValue: true,
    awaitPromise: true,
  });
  const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (exc) throw new Error(`JS error: ${exc.exception?.description ?? exc.text ?? JSON.stringify(exc)}`);
  return (out['result'] as { value?: T } | undefined)?.value as T;
}

describe('plugins/flywheel/ui CDP', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let port = 0;
  let chromeProc: ChildProcess | null = null;
  let wsUrl = '';
  let userDataDir = '';
  let mockScenario = 'normal';
  let mockTriageConflict = false;
  let mockTriageItems = makeMockTriageItems();

  before(async () => {
    if (!CHROME) {
      if (REQUIRE_CDP) throw new Error('IMP_REQUIRE_CDP=1 but Chrome binary not found');
      return;
    }
    server = createServer((req: IncomingMessage, res: ServerResponse) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (u.pathname === '/' || u.pathname === '/index.html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(HARNESS_HTML);
        return;
      }
      if (u.pathname === '/api/flywheel/dashboard') {
        const win = u.searchParams.get('window') ?? '24h';
        const ex = u.searchParams.get('executor') ?? 'all';
        const src = u.searchParams.get('source') ?? 'all';
        const pendingCnt = mockScenario === 'empty'
          ? 0
          : mockTriageItems.filter((it) => it.triage_status === 'pending').length;
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(makeMockDashboard(win, ex, src, mockScenario, pendingCnt)));
        return;
      }
      if (u.pathname === '/api/flywheel/triage' && req.method === 'GET') {
        const status = u.searchParams.get('status') ?? 'pending';
        const src = u.searchParams.get('source') ?? 'all';
        const bySrc = mockScenario === 'empty'
          ? []
          : src === 'all'
            ? mockTriageItems
            : mockTriageItems.filter((it) => it.source_name === src);
        const counts = {
          pending: bySrc.filter((it) => it.triage_status === 'pending').length,
          accepted: bySrc.filter((it) => it.triage_status === 'accepted').length,
          rejected: bySrc.filter((it) => it.triage_status === 'rejected').length,
          deferred: bySrc.filter((it) => it.triage_status === 'deferred').length,
          all: bySrc.length,
        };
        const items = status === 'all' ? bySrc : bySrc.filter((it) => it.triage_status === status);
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify({
          status,
          source: src,
          now_ms: 1_700_000_000_000,
          counts,
          executors: [
            { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', available: true },
            { id: 'alpha', label: 'Alpha', kind: 'alpha', available: true },
          ],
          sources: [
            { id: 'github', label: 'GitHub', kind: 'github', pending_count: mockTriageItems.filter((i) => i.source_name === 'github' && i.triage_status === 'pending').length },
            { id: 'patch_stack', label: 'Patch Stack', kind: 'patch_stack', pending_count: mockTriageItems.filter((i) => i.source_name === 'patch_stack' && i.triage_status === 'pending').length },
          ],
          items,
        }));
        return;
      }
      if (u.pathname.startsWith('/api/flywheel/triage/') && req.method === 'POST') {
        const bindingId = decodeURIComponent(u.pathname.slice('/api/flywheel/triage/'.length));
        const chunks: Buffer[] = [];
        req.on('data', (c: Buffer) => chunks.push(c));
        req.on('end', () => {
          const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}') as {
            action?: string;
            expected_revision?: string;
            executor?: string;
            note?: string;
          };
          const idx = mockTriageItems.findIndex((it) => it.binding_id === bindingId);
          if (idx < 0) {
            res.writeHead(404, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: 'Not found' }));
            return;
          }
          const cur = mockTriageItems[idx]!;
          if (mockTriageConflict || (body.expected_revision && body.expected_revision !== cur.revision_fingerprint)) {
            res.writeHead(409, { 'content-type': 'application/json' });
            res.end(JSON.stringify({
              error: 'Item revision changed before triage could be committed; refresh and review latest revision.',
              current_revision: cur.revision_fingerprint,
            }));
            return;
          }
          const nextStatus =
            body.action === 'accept' ? 'accepted'
              : body.action === 'reject' ? 'rejected'
                : 'deferred';
          const updated = {
            ...cur,
            triage_status: nextStatus,
            re_triage_reason: null,
            triaged_by: 'alice',
            triaged_at: 1_700_000_010_000,
            accepted_revision: nextStatus === 'accepted' ? cur.revision_fingerprint : cur.accepted_revision,
            reason: body.note ?? cur.reason,
            executor_name: body.executor ?? cur.executor_name,
            execution_id: nextStatus === 'accepted' ? 'task-6555' : cur.execution_id,
            execution_url: nextStatus === 'accepted' ? '/?view=tasks&task=task-6555' : cur.execution_url,
            execution_phase: nextStatus === 'accepted' ? 'queued' : cur.execution_phase,
            updated_at_ms: 1_700_000_010_000,
          };
          mockTriageItems[idx] = updated;
          res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ ok: true, binding_id: bindingId, item: updated }));
        });
        return;
      }
      if (u.pathname === '/api/flywheel/health') {
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify({ enabled: true, now_ms: 1_700_000_000_000, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] }));
        return;
      }
      if (u.pathname === '/api/tasks/summary') {
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify({
          count: 140,
          hidden: false,
          preset: 'needs_decision',
          tone: 'warn',
          cap: 99,
          waiting_on_you: 140,
          active: 0,
          total: 140,
        }));
        return;
      }
      if (u.pathname === '/api/mvp/plugins') {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({
          enabled: [{
            name: 'flywheel',
            entryUrl: '/plugin-assets/flywheel/test123/ui/dist/index.js',
            styleUrls: ['/plugin-assets/flywheel/test123/ui/flywheel.css'],
            omnibox: { enabled: true },
          }],
          disabled: [],
        }));
        return;
      }
      if (u.pathname === '/api/settings') {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ sections: [], effective: {}, disabled_plugins: [], pendingRestartKeys: [] }));
        return;
      }
      if (u.pathname.startsWith('/api/')) {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ ok: true, items: [], channels: [], posts: [] }));
        return;
      }
      const fp = resolveAssetPath(u.pathname);
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
    const addr = server.address();
    port = typeof addr === 'object' && addr ? addr.port : 0;

    const tmpBase = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
    userDataDir = mkdtempSync(join(tmpBase, 'fw-cdp-'));
    chromeProc = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        `http://127.0.0.1:${port}/?view=flywheel&window=24h&executor=alpha&source=github`,
      ],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    const debugPort = await new Promise<number>((resPort, rejPort) => {
      const timer = setTimeout(() => rejPort(new Error('Chrome DevTools port timeout')), 15_000);
      let buf = '';
      chromeProc!.stderr?.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//.exec(buf);
        if (m) {
          clearTimeout(timer);
          resPort(Number(m[1]));
        }
      });
    });
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      try {
        const r = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
        if (r.ok) {
          const targets = (await r.json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
          const page = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl);
          if (page?.webSocketDebuggerUrl) {
            wsUrl = page.webSocketDebuggerUrl;
            break;
          }
        }
      } catch {
        // retry
      }
      await new Promise((r) => setTimeout(r, 150));
    }
    assert.ok(wsUrl, 'CDP page WebSocket target must resolve');
  });

  after(async () => {
    try { chromeProc?.kill('SIGKILL'); } catch {}
    try { server?.close(); } catch {}
    if (userDataDir) {
      try { rmSync(userDataDir, { recursive: true, force: true }); } catch {}
    }
  });

  it('verifies Pipeline Status, URL deep-link, charts, toggles, circuit_open, empty state, and 7-slot 4-viewport light/dark geometry', async () => {
    if (!CHROME) return;
    const cdp = await openCdp(wsUrl);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      const deadline = Date.now() + 8_000;
      while (Date.now() < deadline) {
        const ready = await evalJs<boolean>(cdp, 'return Boolean(document.querySelector("imp-flywheel-view .fw-status-grid"))');
        if (ready) break;
        await new Promise((r) => setTimeout(r, 100));
      }

      const initial = await evalJs<{
        firstChildIsStatus: boolean;
        tileLabels: string[];
        approvedVal: string;
        landedVal: string;
        activeSegs: string[];
        plotCount: number;
        stageCount: number;
        execSubRows: number;
        tierRows: number;
        x2Count: number;
        slotOrder: string[];
        pinwheelPresent: boolean;
        errors: unknown[];
      }>(cdp, `
        const wrap = document.querySelector('imp-flywheel-view .fw-wrap');
        const root = wrap?.firstElementChild?.classList.contains('fw-dashboard-root')
          ? wrap.firstElementChild
          : wrap;
        const first = root?.firstElementChild;
        const tiles = Array.from(document.querySelectorAll('imp-flywheel-view .fw-status-tile .fw-tile-label')).map((e) => e.textContent ?? '');
        const vals = Array.from(document.querySelectorAll('imp-flywheel-view .fw-status-tile .fw-tile-value')).map((e) => e.textContent ?? '');
        const activeSegs = Array.from(document.querySelectorAll('imp-flywheel-view .fw-seg-btn[aria-pressed="true"]')).map((e) => e.textContent ?? '');
        const plots = document.querySelectorAll('imp-flywheel-view imp-plot').length;
        const stages = document.querySelectorAll('imp-flywheel-view .fw-stage-card').length;
        const execSubRows = document.querySelectorAll('imp-flywheel-view .fw-stage-exec-pill').length;
        const tierText = document.querySelector('imp-flywheel-view .fw-tier-strip')?.textContent ?? '';
        const tPlot = document.querySelectorAll('imp-flywheel-view imp-plot')[1];
        const tBar = (tPlot?.marks ?? []).find((m) => m.type === 'bar');
        const tBarY = tBar?.data?.y ? Array.from(tBar.data.y) : [];
        const partialMeta = (document.querySelectorAll('imp-flywheel-view .fw-card-meta')[1]?.textContent ?? '').includes('current bar partial');
        const slotOrder = Array.from(document.querySelectorAll('[data-slot-id]')).map((e) => e.getAttribute('data-slot-id') ?? '');
        const pinwheel = Boolean(document.querySelector('[data-slot-id="flywheel"] imp-icon[name="pinwheel"]'));
        return {
          firstChildIsStatus: Boolean(first && first.classList.contains('fw-status-grid')),
          tileLabels: tiles,
          approvedVal: vals[2] ?? '',
          landedVal: vals[4] ?? '',
          activeSegs,
          plotCount: plots,
          stageCount: stages,
          execSubRows,
          tierText,
          tBarY,
          partialMeta,
          slotOrder,
          pinwheelPresent: pinwheel,
          errors: window.__fwCdpErrors || [],
        };
      `);
      assert.equal(initial.firstChildIsStatus, true, 'Pipeline Status 5-tile card must be first child at top');
      assert.deepEqual(initial.tileLabels, ['Queued', 'In Flight', 'Approved', 'Promoting', 'Landed']);
      assert.equal(initial.approvedVal, '1', 'URL deep-link ?executor=alpha sets Approved=1');
      assert.equal(initial.landedVal, '7', 'URL deep-link ?executor=alpha sets Landed=7');
      assert.ok(initial.activeSegs.includes('24h'), '24h pill active from URL');
      assert.ok(initial.activeSegs.some((s) => s.startsWith('Alpha')), 'Alpha pill active from URL');
      assert.ok(initial.activeSegs.some((s) => s.startsWith('GitHub')), 'GitHub pill active from URL');
      assert.equal(initial.plotCount, 2, 'Queueing Pressure + Landing Throughput plots');
      assert.equal(initial.stageCount, 6, '6 stage dwell cards');
      assert.ok(initial.execSubRows >= 4, `per-executor breakdown rows visible inside funnel (${initial.execSubRows})`);
      assert.ok(initial.tierText.includes('Docs 4') && initial.tierText.includes('UI 1') && initial.tierText.includes('Binary 1'), `batch-tier mix strip rendered (${initial.tierText})`);
      assert.equal(initial.partialMeta, true, 'throughput header notes current bar partial');
      assert.equal(initial.tBarY[3], initial.tBarY[2] * 2, `partial-hour x2 rate scaling (${JSON.stringify(initial.tBarY)})`);
      assert.equal(initial.pinwheelPresent, true, 'pinwheel icon present in nav');
      const tasksIdx = initial.slotOrder.indexOf('tasks');
      const fwIdx = initial.slotOrder.indexOf('flywheel');
      assert.ok(tasksIdx >= 0 && fwIdx === tasksIdx + 1, `flywheel must appear right after tasks (${JSON.stringify(initial.slotOrder)})`);
      assert.deepEqual(initial.errors, [], 'zero runtime errors on load');

      // Verify Human Triage Queue rendering, strict HTTPS link gating, CAS conflict, and Accept round-trip.
      const triageDeadline = Date.now() + 5_000;
      while (Date.now() < triageDeadline) {
        const ready = await evalJs<boolean>(cdp, 'return document.querySelectorAll("imp-flywheel-view .fw-triage-item").length >= 2');
        if (ready) break;
        await new Promise((r) => setTimeout(r, 50));
      }
      const triageInitial = await evalJs<{
        pendingText: string;
        itemIds: string[];
        prLinkHref: string | null;
        prLinkRel: string | null;
        prLinkTarget: string | null;
        unsafeLinkCount: number;
        retriageText: string;
        trustedText: string;
        fwBadgeText: string;
      }>(cdp, `
        const card = document.querySelector('imp-flywheel-view .fw-triage-card');
        const pendingText = card?.querySelector('[data-part="triage-pending"]')?.textContent ?? '';
        const items = Array.from(card?.querySelectorAll('.fw-triage-item') ?? []);
        const prItem = items.find((e) => e.getAttribute('data-binding-id') === 'fw-bind-pr-42');
        const issueItem = items.find((e) => e.getAttribute('data-binding-id') === 'fw-bind-issue-9');
        const prLink = prItem?.querySelector('.fw-triage-ext-link');
        const fwBadge = document.querySelector('[data-widget="workbench.nav"] [data-slot-id="flywheel"] imp-badge');
        return {
          pendingText,
          itemIds: items.map((e) => e.getAttribute('data-binding-id') ?? ''),
          prLinkHref: prLink?.getAttribute('href') ?? null,
          prLinkRel: prLink?.getAttribute('rel') ?? null,
          prLinkTarget: prLink?.getAttribute('target') ?? null,
          unsafeLinkCount: issueItem?.querySelectorAll('a').length ?? -1,
          retriageText: prItem?.querySelector('.fw-triage-retriage')?.textContent ?? '',
          trustedText: issueItem?.textContent ?? '',
          fwBadgeText: fwBadge?.textContent ?? '',
        };
      `);
      assert.equal(triageInitial.pendingText, '2 pending', 'triage pending chip shows 2 pending');
      assert.deepEqual(triageInitial.itemIds, ['fw-bind-pr-42', 'fw-bind-issue-9']);
      assert.equal(triageInitial.prLinkHref, 'https://github.com/org/repo/pull/42', 'safe HTTPS PR link rendered');
      assert.equal(triageInitial.prLinkTarget, '_blank');
      assert.equal(triageInitial.prLinkRel, 'noopener noreferrer');
      assert.equal(triageInitial.unsafeLinkCount, 0, 'javascript: URL must NOT render an anchor');
      assert.equal(triageInitial.retriageText, 'Updated since review');
      assert.ok(triageInitial.trustedText.includes('trusted'), 'trusted_author chip rendered');

      // Triage executor picker uses <imp-select> (0 raw <select>) and stays open across live setState refreshes.
      const triageSelectOk = await evalJs<{
        rawCount: number;
        impCount: number;
        stayedOpen: boolean;
        keptDraft: string;
      }>(cdp, `
        const view = document.querySelector('imp-flywheel-view');
        const card = view.querySelector('.fw-triage-card');
        const rawCount = view.querySelectorAll('select').length;
        const sels = card.querySelectorAll('imp-select.fw-triage-select');
        const sel = sels[0];
        sel.show();
        view.setState({ triageLoading: true });
        view.setState({ triageLoading: false });
        const stayedOpen = sel.open && card.querySelectorAll('imp-select.fw-triage-select')[0] === sel;
        sel.hide();
        sel.selectValue('alpha');
        return Promise.resolve().then(() => Promise.resolve()).then(() => ({
          rawCount,
          impCount: sels.length,
          stayedOpen,
          keptDraft: card.querySelectorAll('imp-select.fw-triage-select')[0]?.value ?? '',
        }));
      `);
      assert.equal(triageSelectOk.rawCount, 0, 'flywheel view renders zero raw <select> elements');
      assert.equal(triageSelectOk.impCount, 2, 'each pending triage item renders an <imp-select> executor picker');
      assert.equal(triageSelectOk.stayedOpen, true, 'open triage <imp-select> survives live refresh');
      assert.equal(triageSelectOk.keptDraft, 'alpha', 'selected executor draft persists after deferred re-render');

      // Test 409 CAS conflict preserves draft note and surfaces inline conflict banner.
      mockTriageConflict = true;
      await evalJs(cdp, `
        const prItem = document.querySelector('imp-flywheel-view .fw-triage-item[data-binding-id="fw-bind-pr-42"]');
        const note = prItem.querySelector('input.fw-triage-note');
        note.value = 'LGTM ship it';
        note.dispatchEvent(new Event('input', { bubbles: true }));
        prItem.querySelector('imp-button[data-triage-action="accept"]')?.click();
      `);
      await new Promise((r) => setTimeout(r, 150));
      const conflictState = await evalJs<{ bannerText: string; noteValue: string }>(cdp, `
        const prItem = document.querySelector('imp-flywheel-view .fw-triage-item[data-binding-id="fw-bind-pr-42"]');
        return {
          bannerText: prItem?.querySelector('[role="alert"].fw-triage-conflict')?.textContent ?? '',
          noteValue: prItem?.querySelector('input.fw-triage-note')?.value ?? '',
        };
      `);
      assert.ok(conflictState.bannerText.includes('revision changed'), `409 CAS conflict banner rendered (${conflictState.bannerText})`);
      assert.equal(conflictState.noteValue, 'LGTM ship it', 'draft note preserved across 409 conflict');

      // Test successful Accept transitions binding to Accepted and updates counts.
      mockTriageConflict = false;
      await evalJs(cdp, `
        const prItem = document.querySelector('imp-flywheel-view .fw-triage-item[data-binding-id="fw-bind-pr-42"]');
        prItem.querySelector('imp-button[data-triage-action="accept"]')?.click();
      `);
      await new Promise((r) => setTimeout(r, 180));
      const afterAccept = await evalJs<{ pendingText: string; itemIds: string[] }>(cdp, `
        const card = document.querySelector('imp-flywheel-view .fw-triage-card');
        return {
          pendingText: card?.querySelector('[data-part="triage-pending"]')?.textContent ?? '',
          itemIds: Array.from(card?.querySelectorAll('.fw-triage-item') ?? []).map((e) => e.getAttribute('data-binding-id') ?? ''),
        };
      `);
      assert.equal(afterAccept.pendingText, '1 pending', 'Accept decrements pending count to 1');
      assert.deepEqual(afterAccept.itemIds, ['fw-bind-issue-9']);

      // Switch to Accepted tab to verify accepted item & execution link appear, then return to Pending.
      await evalJs(cdp, `
        document.querySelector('imp-flywheel-view [data-triage-tab="accepted"]')?.click();
      `);
      await new Promise((r) => setTimeout(r, 150));
      const acceptedTabIds = await evalJs<string[]>(cdp, `
        return Array.from(document.querySelectorAll('imp-flywheel-view .fw-triage-item')).map((e) => e.getAttribute('data-binding-id') ?? '');
      `);
      assert.ok(acceptedTabIds.includes('fw-bind-pr-42'), 'Accepted tab includes newly accepted PR');
      await evalJs(cdp, `
        document.querySelector('imp-flywheel-view [data-triage-tab="pending"]')?.click();
      `);
      await new Promise((r) => setTimeout(r, 120));

      // Test Pressure By-Executor toggle + 7d + All Executors filter -> URL sync.
      await evalJs(cdp, `
        const btns = Array.from(document.querySelectorAll('imp-flywheel-view .fw-seg-btn'));
        btns.find((b) => b.textContent === 'By Executor')?.click();
      `);
      await new Promise((r) => setTimeout(r, 80));
      const pressureSeriesNames = await evalJs<string[]>(cdp, `
        const p = document.querySelectorAll('imp-flywheel-view imp-plot')[0];
        return (p?.marks ?? []).map((m) => m.label);
      `);
      assert.deepEqual(pressureSeriesNames, ['Alpha'], 'By Executor mode filters to active executor Alpha');

      await evalJs(cdp, `
        const btns = Array.from(document.querySelectorAll('imp-flywheel-view .fw-seg-btn'));
        btns.find((b) => b.textContent === '7d')?.click();
      `);
      await new Promise((r) => setTimeout(r, 150));
      await evalJs(cdp, `
        document.querySelector('imp-flywheel-view .fw-filter-toggle')?.click();
        const btns = Array.from(document.querySelectorAll('imp-flywheel-view .fw-seg-btn'));
        btns.find((b) => b.textContent === 'All')?.click();
        document.querySelector('imp-flywheel-view .fw-filter-toggle')?.click();
      `);
      await new Promise((r) => setTimeout(r, 150));
      const allExecutorSeries = await evalJs<string[]>(cdp, `
        const p = document.querySelectorAll('imp-flywheel-view imp-plot')[0];
        return (p?.marks ?? []).map((m) => m.label);
      `);
      assert.deepEqual(allExecutorSeries, ['Impromptu', 'Alpha'], 'By Executor mode shows all executors after selecting All');
      const syncedUrl = await evalJs<{ search: string; landedVal: string }>(cdp, `
        const vals = Array.from(document.querySelectorAll('imp-flywheel-view .fw-status-tile .fw-tile-value')).map((e) => e.textContent ?? '');
        return { search: location.search, landedVal: vals[4] ?? '' };
      `);
      assert.ok(syncedUrl.search.includes('window=7d'), `URL updated with window=7d (${syncedUrl.search})`);
      assert.equal(syncedUrl.search.includes('executor='), false, 'All executors removes executor param from URL');
      assert.equal(syncedUrl.landedVal, '21', 'All executors updates Landed tile to 21');

      // Test circuit_open lane highlight.
      mockScenario = 'circuit_open';
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-controls imp-button')?.click();`);
      await new Promise((r) => setTimeout(r, 150));
      const circuitText = await evalJs<{ openPill: boolean; pulseTone: string; text: string }>(cdp, `
        const chips = Array.from(document.querySelectorAll('imp-flywheel-view .fw-lane-rows .fw-chip[data-tone="danger"]'));
        const cb = chips.find((c) => (c.textContent ?? '').includes('parked'));
        const pulse = document.querySelector('imp-flywheel-view .fw-pulse-card');
        return { openPill: Boolean(cb), pulseTone: pulse?.getAttribute('data-tone') ?? '', text: cb?.textContent ?? '' };
      `);
      assert.equal(circuitText.openPill, true, 'circuit_open renders danger lane chip');
      assert.equal(circuitText.pulseTone, 'danger', 'circuit_open promotes danger tone on top pulse bar');
      assert.ok(circuitText.text.includes('3 parked'), `circuit_open text includes parked count (${circuitText.text})`);

      // Test empty-window zero-state (no false bottleneck warning for 'none', collapsed idle/triage/health).
      mockScenario = 'empty';
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-controls imp-button')?.click();`);
      await new Promise((r) => setTimeout(r, 150));
      const emptyCheck = await evalJs<{ emptyPresent: boolean; landedVal: string; idle: boolean; falseWarn: boolean; healthCollapsed: boolean }>(cdp, `
        const vals = Array.from(document.querySelectorAll('imp-flywheel-view .fw-status-tile .fw-tile-value')).map((e) => e.textContent ?? '');
        const sub = document.querySelector('imp-flywheel-view .fw-items-list .fw-tile-sub');
        const pulse = document.querySelector('imp-flywheel-view .fw-pulse-card');
        const bBar = document.querySelector('imp-flywheel-view .fw-bottleneck-bar');
        const health = document.querySelector('imp-flywheel-view .fw-health-card');
        return {
          emptyPresent: Boolean(sub && (sub.textContent ?? '').includes('No matching flywheel items')),
          landedVal: vals[4] ?? '',
          idle: pulse?.getAttribute('data-idle') === 'true',
          falseWarn: bBar?.getAttribute('data-warn') === 'true',
          healthCollapsed: health?.getAttribute('data-collapsed') === 'true',
        };
      `);
      assert.equal(emptyCheck.emptyPresent, true, 'empty-window zero-state renders cleanly');
      assert.equal(emptyCheck.landedVal, '0', 'empty-window Landed tile renders 0');
      assert.equal(emptyCheck.idle, true, 'healthy idle pulse bar collapses to single-line idle state');
      assert.equal(emptyCheck.falseWarn, false, 'bottleneck_stage="none" must not trigger warning state');
      assert.equal(emptyCheck.healthCollapsed, true, 'empty health scorecard collapses cleanly');

      // Restore normal state and test preserveDom + 4d plot axis integrity + all 4 viewports x 2 themes.
      mockScenario = 'normal';
      mockTriageItems = makeMockTriageItems();
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-controls imp-button')?.click();`);
      await new Promise((r) => setTimeout(r, 180));

      // Verify preserveDom keeps chip, plot, stage-row, item-row identity and selected state across refresh.
      await evalJs(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const chip = v.querySelector('.fw-status-tile[data-stage="in_flight"]');
        chip.click();
        const sc = v.querySelector('.fw-scroll');
        sc.scrollTop = 40;
        window.__fwRefs = {
          chip,
          plot: v.querySelector('imp-plot'),
          stage: v.querySelector('.fw-stage-card[data-stage="queued"]'),
          item: v.querySelector('.fw-item-row[data-item-id="task-6488"]'),
          scrollTop: sc.scrollTop,
        };
        v.querySelector('.fw-controls imp-button')?.click();
      `);
      await new Promise((r) => setTimeout(r, 180));
      const preserved = await evalJs<{
        sameChip: boolean; samePlot: boolean; sameStage: boolean; sameItem: boolean; stillSelected: boolean; sameScroll: boolean;
      }>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const r = window.__fwRefs;
        const out = {
          sameChip: v.querySelector('.fw-status-tile[data-stage="in_flight"]') === r.chip,
          samePlot: v.querySelector('imp-plot') === r.plot,
          sameStage: v.querySelector('.fw-stage-card[data-stage="queued"]') === r.stage,
          sameItem: v.querySelector('.fw-item-row[data-item-id="task-6488"]') === r.item,
          stillSelected: r.chip?.getAttribute('aria-pressed') === 'true',
          sameScroll: v.querySelector('.fw-scroll').scrollTop === r.scrollTop,
        };
        r.chip.click();
        return out;
      `);
      assert.deepEqual(preserved, {
        sameChip: true, samePlot: true, sameStage: true, sameItem: true, stillSelected: true, sameScroll: true,
      }, 'live refresh must preserve DOM identity, stage selection, and scroll position');

      // Verify large-payload (500 triage / 250 queue) sync-render budget, pagination, keyed DOM
      // identity, focus/selection/disclosure preservation, warming hint, and zero redundant plot redraws.
      const perf = await evalJs<{
        visibleTriage: number;
        visibleQueue: number;
        domNodes: number;
        footText: string;
        warmingAttr: string | null;
        warmingMeta: string;
        syncLoadMs: number;
        syncSameMs: number;
        syncOneTriageMs: number;
        plotCallsOnNoop: number;
        plotCallsOnChange: number;
        sameFirstTriage: boolean;
        sameSecondTriage: boolean;
        sameHealthSuite: boolean;
        keptFocusAndSel: boolean;
        keptHealthCollapsed: boolean;
        healthErrShown: boolean;
        afterMoreTriage: number;
      }>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const now = 1_700_000_000_000;
        const HOUR = 3_600_000;
        const pBuckets = Array.from({ length: 48 }, (_, i) => ({
          ts_ms: now - (48 - i) * 2 * HOUR,
          label: '',
          by_stage: { queued: 4 + (i % 3), working: 6, in_review: 2, approved: 1, submitted: 1 },
          by_executor: { impromptu: { queued: 4 + (i % 3), working: 6, in_review: 2, approved: 1, submitted: 1 } },
          total: 14 + (i % 3),
        }));
        const tBuckets = Array.from({ length: 48 }, (_, i) => ({
          ts_ms: now - (48 - i) * 2 * HOUR,
          label: '',
          partial: i === 47,
          elapsed_fraction: i === 47 ? 0.5 : 1,
          total: 2,
          rate_per_hr: 1,
          rolling_avg_per_hr: 1,
          by_executor: { impromptu: 2 },
          rate_by_executor: { impromptu: 1 },
          by_tier: { docs: 0, ui: 1, binary: 1, other: 0 },
        }));
        const bigDash = {
          window: '4d',
          executor: 'all',
          source: 'all',
          now_ms: now,
          compute_ms: 1.5,
          warming: true,
          executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'store', active_count: 120, landed_count: 130, changes_per_hr: 1.4, available: true, updated_at_ms: now, stale: false }],
          sources: [{ id: 'feedback', label: 'Feedback', kind: 'store_channel', active_count: 120, landed_count: 130 }],
          summary: {
            pending_triage_count: 500, active_wip: 120, queued: 20, todo_count: 18, blocked_count: 2,
            working: 60, in_review: 20, in_flight: 80, workers_active: 8, workers_max: 10,
            reviewers_active: 2, approved: 10, submitted: 10, promoting_refs: null,
            landed_in_window: 130, landed_today: 20, landed_last_1h: 2, changes_per_hr: 1.4,
            rolling_changes_per_hr: 1.0, bottleneck_stage: 'working', bottleneck_reason: '60 item(s) in Working (oldest 90m)',
            median_cycle_ms: 1_800_000, p90_cycle_ms: 5_400_000,
          },
          stages: [
            { id: 'queued', label: 'Queued', is_active: true, count: 20, by_executor: { impromptu: 20 }, median_dwell_ms: 600_000, p90_dwell_ms: 1_200_000, oldest_age_ms: 1_800_000, oldest_item_id: 'task-b-0', is_bottleneck: false },
            { id: 'working', label: 'Working', is_active: true, count: 60, by_executor: { impromptu: 60 }, median_dwell_ms: 900_000, p90_dwell_ms: 3_600_000, oldest_age_ms: 5_400_000, oldest_item_id: 'task-b-1', is_bottleneck: true },
            { id: 'in_review', label: 'In Review', is_active: true, count: 20, by_executor: { impromptu: 20 }, median_dwell_ms: 300_000, p90_dwell_ms: 600_000, oldest_age_ms: 900_000, oldest_item_id: 'task-b-2', is_bottleneck: false },
            { id: 'approved', label: 'Approved', is_active: true, count: 10, by_executor: { impromptu: 10 }, median_dwell_ms: 120_000, p90_dwell_ms: 300_000, oldest_age_ms: 400_000, oldest_item_id: 'task-b-3', is_bottleneck: false },
            { id: 'submitted', label: 'Submitted', is_active: true, count: 10, by_executor: { impromptu: 10 }, median_dwell_ms: 120_000, p90_dwell_ms: 300_000, oldest_age_ms: 400_000, oldest_item_id: 'task-b-4', is_bottleneck: false },
            { id: 'landed', label: 'Landed', is_active: false, count: 130, by_executor: { impromptu: 130 }, median_dwell_ms: null, p90_dwell_ms: null, oldest_age_ms: null, oldest_item_id: null, is_bottleneck: false },
          ],
          pressure_series: { bucket_ms: 2 * HOUR, buckets: pBuckets },
          throughput_series: { bucket_ms: 2 * HOUR, buckets: tBuckets },
          lane_health: {
            submit_lane: { state: 'draining', queued: 10, active: 0 },
            promote_lane: { state: 'promoting', promoting: 10, last_promoted_rev: 1001 },
            circuit_breaker: { state: 'closed', parked_count: 0 },
          },
          items: Array.from({ length: 250 }, (_, i) => ({
            id: 'task-b-' + i,
            title: 'Queue item ' + i,
            executor_id: 'impromptu',
            executor_label: 'Impromptu',
            source_id: 'feedback',
            source_label: 'Feedback',
            stage: i < 120 ? 'working' : 'landed',
            stage_label: i < 120 ? 'Working' : 'Landed',
            is_active: i < 120,
            raw_status: i < 120 ? 'in_progress' : 'done',
            priority: i % 3,
            stage_age_ms: 60_000 * (i + 1),
            total_age_ms: 120_000 * (i + 1),
            batch_tier: 'ui',
            change_ref: String(1000 + i),
            url: '/?view=tasks&task=task-b-' + i,
          })),
        };
        const bigTriage = {
          status: 'pending',
          source: 'all',
          now_ms: now,
          truncated: true,
          counts: { pending: 1200, accepted: 0, rejected: 0, deferred: 0, all: 1200 },
          executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'impromptu', available: true }],
          sources: [{ id: 'feedback', label: 'Feedback', kind: 'store_channel', pending_count: 1200 }],
          items: Array.from({ length: 500 }, (_, i) => ({
            binding_id: 'fw-flood-' + i,
            source_name: 'feedback',
            source_label: 'Feedback',
            source_item_id: 'fb-' + i,
            dedup_key: 'fb-' + i,
            item_kind: 'feedback',
            kind_badge: 'feedback',
            kind_label: 'Feedback',
            author: 'reporter',
            trusted_author: true,
            title: 'Triage item ' + i,
            body_preview: 'Compact preview ' + i,
            url: null,
            labels: ['ui', 'perf'],
            file_scopes: ['plugins/flywheel/**'],
            priority: 1,
            revision_fingerprint: 'sha256:abcdef0123456789' + i,
            head_sha: null,
            snapshot_id: null,
            triage_status: 'pending',
            re_triage_reason: null,
            prior_revision: null,
            triaged_by: null,
            triaged_at: null,
            accepted_revision: null,
            reason: null,
            defer_until_ms: null,
            executor_name: 'impromptu',
            execution_id: null,
            execution_url: null,
            execution_phase: 'awaiting_triage',
            created_at_ms: now - 60_000,
            updated_at_ms: now - 60_000,
          })),
        };
        const bigHealth = {
          enabled: true,
          now_ms: now,
          ratchet_warn_pct: 80,
          open_triage_count: 2,
          suites: [{
            suite_id: 'arch-static',
            label: 'Arch Static',
            kind: 'static',
            gate: 'triage',
            last_run_at_ms: now - 120_000,
            last_status: 'warn',
            ratchet_ok: true,
            open_violations_count: 115,
            metrics: [{ id: 'edges', label: 'Edges', value: 6, unit: 'edges', direction: 'down', baseline: 6, target: 0 }],
            open_violations: [{ summary: 'Sample violation', severity: 'warn', fingerprint: 'fp1', detail: 'd' }],
            history: [{ ts_ms: now - 120_000, status: 'warn', ratchet_ok: true, violation_count: 1, duration_ms: 50 }],
          }],
        };
        v.setState({ data: bigDash, triage: bigTriage, healthData: bigHealth, healthError: 'transient warning', loading: false, triageLoading: false, window: '4d' });
        const visibleTriage = v.querySelectorAll('.fw-triage-item').length;
        const visibleQueue = v.querySelectorAll('.fw-item-row').length;
        const domNodes = v.querySelectorAll('*').length;
        const footText = v.querySelector('.fw-triage-foot .fw-inline-meta')?.textContent ?? '';
        const warmingAttr = v.querySelector('.fw-dashboard-root')?.getAttribute('data-warming') ?? null;
        const warmingMeta = v.querySelector('.fw-bottleneck-meta')?.textContent ?? '';
        const healthErrShown = (v.querySelector('.fw-health-err')?.textContent ?? '').includes('transient warning');
        const firstTriage = v.querySelectorAll('.fw-triage-item')[0];
        const secondTriage = v.querySelectorAll('.fw-triage-item')[1];
        const healthSuite = v.querySelector('.fw-health-suite[data-suite-id="arch-static"]');
        const note1 = secondTriage.querySelector('input.fw-triage-note');
        note1.value = 'keep cursor';
        note1.dispatchEvent(new Event('input', { bubbles: true }));
        note1.focus();
        note1.setSelectionRange(2, 6);

        const plots = Array.from(v.querySelectorAll('imp-plot'));
        const origs = plots.map((p) => p.setProps);
        let plotCalls = 0;
        plots.forEach((p, idx) => { p.setProps = (...a) => { plotCalls += 1; return origs[idx].apply(p, a); }; });

        const d2 = JSON.parse(JSON.stringify(bigDash));
        d2.warming = false;
        const t2 = JSON.parse(JSON.stringify(bigTriage));
        const h2 = JSON.parse(JSON.stringify(bigHealth));
        const t3 = JSON.parse(JSON.stringify(bigTriage));
        t3.items[0].title = 'Triage item 0 updated';
        t3.items[0].revision_fingerprint = 'sha256:9999999999999999';

        const s0 = performance.now();
        v.setState({ loading: true });
        const syncLoadMs = performance.now() - s0;

        const s1 = performance.now();
        v.setState({ data: d2, triage: t2, healthData: h2, loading: false });
        const syncSameMs = performance.now() - s1;

        const s2 = performance.now();
        v.setState({ triage: t3 });
        const syncOneTriageMs = performance.now() - s2;

        const plotCallsOnNoop = plotCalls;
        const sameFirstTriage = v.querySelectorAll('.fw-triage-item')[0] === firstTriage;
        const sameSecondTriage = v.querySelectorAll('.fw-triage-item')[1] === secondTriage;
        const sameHealthSuite = v.querySelector('.fw-health-suite[data-suite-id="arch-static"]') === healthSuite;
        const keptFocusAndSel = document.activeElement === note1 && note1.selectionStart === 2 && note1.selectionEnd === 6;

        // Collapse health card and verify disclosure survives a subsequent refresh.
        v.querySelector('.fw-health-card .fw-triage-toggle')?.click();
        v.setState({ healthData: JSON.parse(JSON.stringify(bigHealth)) });
        const keptHealthCollapsed = v.querySelector('.fw-health-card')?.getAttribute('data-collapsed') === 'true';

        // Changing only pressure series updates only the pressure plot (1 setProps call).
        // Update both by_stage and by_executor consistently (view may be in By Executor mode).
        const d3 = JSON.parse(JSON.stringify(d2));
        d3.pressure_series.buckets[0].by_stage.working = 99;
        d3.pressure_series.buckets[0].by_executor.impromptu.working = 99;
        d3.pressure_series.buckets[0].total = 107;
        v.setState({ data: d3 });
        const plotCallsOnChange = plotCalls - plotCallsOnNoop;
        plots.forEach((p, idx) => { p.setProps = origs[idx]; });

        // Progressive pagination expands triage by 20 items at a time.
        v.querySelector('[data-triage-more="true"]')?.click();
        const afterMoreTriage = v.querySelectorAll('.fw-triage-item').length;
        return {
          visibleTriage, visibleQueue, domNodes, footText, warmingAttr, warmingMeta,
          syncLoadMs, syncSameMs, syncOneTriageMs, plotCallsOnNoop, plotCallsOnChange,
          sameFirstTriage, sameSecondTriage, sameHealthSuite, keptFocusAndSel,
          keptHealthCollapsed, healthErrShown, afterMoreTriage,
        };
      `);
      assert.equal(perf.visibleTriage, 20, 'triage list caps initial render to 20 cards');
      assert.equal(perf.visibleQueue, 25, 'queue list caps initial render to 25 rows');
      assert.ok(perf.domNodes < 3_000, `500-triage/250-queue DOM must stay bounded (got ${perf.domNodes})`);
      assert.equal(perf.footText, 'Showing 20 of 1200 (latest 500 loaded)');
      assert.equal(perf.warmingAttr, 'true');
      assert.ok(perf.warmingMeta.includes('indexing history'), `warming hint visible (${perf.warmingMeta})`);
      assert.equal(perf.healthErrShown, true, 'healthError remains visible alongside populated suites');
      assert.equal(perf.plotCallsOnNoop, 0, 'loading/identical-clone/triage-only updates skip plot.setProps');
      assert.equal(perf.plotCallsOnChange, 1, 'pressure-only edit updates only the pressure plot');
      assert.equal(perf.sameFirstTriage, true, 'updated triage card keeps DOM identity');
      assert.equal(perf.sameSecondTriage, true, 'sibling triage card keeps DOM identity');
      assert.equal(perf.sameHealthSuite, true, 'health suite card keeps DOM identity');
      assert.equal(perf.keptFocusAndSel, true, 'triage note focus and selection survive live refresh');
      assert.equal(perf.keptHealthCollapsed, true, 'health disclosure state survives live refresh');
      assert.equal(perf.afterMoreTriage, 40, 'Show 20 more reveals next 20 triage cards');
      assert.ok(perf.syncLoadMs <= 16.6, `loading-flag sync render exceeded 16.6ms: ${perf.syncLoadMs.toFixed(2)}ms`);
      assert.ok(perf.syncSameMs <= 16.6, `identical-refresh sync render exceeded 16.6ms: ${perf.syncSameMs.toFixed(2)}ms`);
      assert.ok(perf.syncOneTriageMs <= 16.6, `single-triage-edit sync render exceeded 16.6ms: ${perf.syncOneTriageMs.toFixed(2)}ms`);

      // Verify 4d multi-day, 4-digit chip counts, sparse 1-bucket, and all-zero plot axes never clip or overlap at 375px/443px.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await evalJs(cdp, `window.__fwCdp.themeMod.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });`);
      await new Promise((r) => setTimeout(r, 80));
      const axisAudit = await evalJs<Array<{
        name: string;
        chipSingleRow: boolean;
        chipStripOverflow: number;
        plots: Array<{ yLabels: string[]; xLabels: string[]; clipped: string[]; overlaps: number; hasNaN: boolean }>;
      }>>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const HOUR = 3600000;
        const start = Date.UTC(2026, 11, 18, 10, 0, 0);
        const mkDash = (mode) => {
          const count = mode === 'single' ? 1 : 49;
          const pb = [], tb = [];
          for (let i = 0; i < count; i++) {
            const ts = start + i * 2 * HOUR;
            const q = mode === 'zero' ? 0 : mode === 'single' ? 1 : (i > 40 ? 20 : 0);
            const w = mode === 'zero' ? 0 : mode === 'single' ? 0 : (i > 40 ? 16 : 0);
            const r = mode === 'zero' ? 0 : mode === 'single' ? 1 : (i === 44 ? 13 : i > 42 ? 6.5 : 0);
            pb.push({ ts_ms: ts, label: '', by_stage: { queued: q, working: w, in_review: 0, approved: 0, submitted: 0 }, by_executor: { impromptu: { queued: q, working: w } }, total: q + w });
            tb.push({ ts_ms: ts, label: '', partial: i === count - 1, elapsed_fraction: 0.5, total: r, rate_per_hr: r, rolling_avg_per_hr: r * 0.5, by_executor: { impromptu: r }, rate_by_executor: { impromptu: r }, by_tier: { docs: 0, ui: 0, binary: 0 } });
          }
          return {
            window: '4d', executor: 'all', source: 'all', now_ms: start + 98 * HOUR, compute_ms: 12,
            executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'impromptu', active_count: 123, landed_count: 4321, changes_per_hr: 12.4, available: true, updated_at_ms: start, stale: false }],
            sources: [{ id: 'store', label: 'Store', kind: 'store', active_count: 123, landed_count: 4321 }],
            summary: {
              pending_triage_count: 0, active_wip: 123, queued: 1234, todo_count: 1200, blocked_count: 34,
              working: 99, in_review: 12, in_flight: 111, workers_active: 12, workers_max: 20, reviewers_active: 2,
              approved: 456, submitted: 78, promoting_refs: '1050647136..5042', landed_in_window: 4321,
              landed_today: 120, landed_last_1h: 8, changes_per_hr: 12.4, rolling_changes_per_hr: 4.5,
              bottleneck_stage: 'queued', bottleneck_reason: '1234 item(s) in Queued (oldest 760m)',
              median_cycle_ms: 10800000, p90_cycle_ms: 20400000,
            },
            stages: [],
            pressure_series: { bucket_ms: 2 * HOUR, buckets: pb },
            throughput_series: { bucket_ms: 2 * HOUR, buckets: tb },
            lane_health: {
              submit_lane: { state: 'verifying', queued: 5, active: 1 },
              promote_lane: { state: 'promoting', promoting: 4, last_promoted_rev: 1050510165 },
              circuit_breaker: { state: 'partial', parked_count: 15 },
            },
            items: [],
          };
        };
        const inspectPlot = (pl) => {
          const cv = pl.querySelector('canvas');
          const cw = cv.getBoundingClientRect().width;
          const calls = [];
          const orig = CanvasRenderingContext2D.prototype.fillText;
          CanvasRenderingContext2D.prototype.fillText = function (text, x, y, maxW) {
            if (this.canvas === cv && (x !== 0 || y !== 0)) {
              const tw = this.measureText(String(text)).width;
              const left = this.textAlign === 'right' ? x - tw : this.textAlign === 'left' ? x : x - tw / 2;
              calls.push({ text: String(text), align: this.textAlign, left, right: left + tw, y });
            }
            return maxW !== undefined ? orig.call(this, text, x, y, maxW) : orig.call(this, text, x, y);
          };
          try { pl.renderNow(); } finally { CanvasRenderingContext2D.prototype.fillText = orig; }
          const yCalls = calls.filter((c) => c.align === 'right');
          const xCalls = calls.filter((c) => c.align === 'center').sort((a, b) => a.left - b.left);
          const clipped = calls.filter((c) => c.left < 0 || c.right > cw + 0.5).map((c) => c.text + '@' + c.left.toFixed(1));
          let overlaps = 0;
          for (let i = 1; i < xCalls.length; i++) {
            if (xCalls[i].left < xCalls[i - 1].right + 2) overlaps += 1;
          }
          return {
            yLabels: yCalls.map((c) => c.text),
            xLabels: xCalls.map((c) => c.text),
            clipped,
            overlaps,
            hasNaN: calls.some((c) => c.text.includes('NaN')),
          };
        };
        return ['4d', 'single', 'zero'].map((name) => {
          v.setState({ data: mkDash(name), window: '4d', loading: false });
          const strip = v.querySelector('.fw-status-strip');
          const rects = Array.from(v.querySelectorAll('.fw-status-tile')).map((c) => c.getBoundingClientRect());
          return {
            name,
            chipSingleRow: rects.length === 5 && rects.every((r) => Math.abs(r.top - rects[0].top) <= 1),
            chipStripOverflow: strip.scrollWidth - strip.clientWidth,
            plots: Array.from(v.querySelectorAll('imp-plot')).map(inspectPlot),
          };
        });
      `);
      for (const entry of axisAudit) {
        assert.equal(entry.chipSingleRow, true, `${entry.name}: 4-digit chips stay on one row`);
        assert.ok(entry.chipStripOverflow <= 1, `${entry.name}: 4-digit chip strip overflow=${entry.chipStripOverflow}`);
        assert.deepEqual(entry.plots[0]?.xLabels, entry.plots[1]?.xLabels, `${entry.name}: synced plots share identical X ticks`);
        for (const pl of entry.plots) {
          assert.deepEqual(pl.clipped, [], `${entry.name}: zero clipped axis ticks`);
          assert.equal(pl.overlaps, 0, `${entry.name}: zero overlapping X ticks (${JSON.stringify(pl.xLabels)})`);
          assert.equal(pl.hasNaN, false, `${entry.name}: zero NaN axis ticks`);
          assert.ok(pl.xLabels.length >= 2, `${entry.name}: >=2 X ticks (${JSON.stringify(pl.xLabels)})`);
          assert.equal(new Set(pl.xLabels).size, pl.xLabels.length, `${entry.name}: unique X ticks`);
          assert.ok(pl.yLabels.length >= 2 && pl.yLabels[0] === '0', `${entry.name}: Y axis anchored at 0 (${JSON.stringify(pl.yLabels)})`);
          assert.equal(new Set(pl.yLabels).size, pl.yLabels.length, `${entry.name}: unique Y ticks`);
        }
      }

      // Regression (R2): overlapping or duplicate-adjacent X ticks must step by a uniform stride (2, 3, ...),
      // never collapsing to a single tick [xt[0]] on narrow 375px/443px plots (e.g. 48h mdhm brush zoom).
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
      await new Promise((r) => setTimeout(r, 80));
      const strideAudit = await evalJs<Array<{
        name: string;
        candidates: string[];
        rendered: string[];
        overlaps: number;
        clipped: string[];
        tickXs: number[];
      }>>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const pl = v.querySelector('imp-plot');
        const HOUR = 3600000;
        const start = Date.UTC(2026, 11, 18, 10, 0, 0);
        const measure = (target, name, candidates) => {
          const cv = target.querySelector('canvas');
          const cw = cv.getBoundingClientRect().width;
          const calls = [];
          const origFill = CanvasRenderingContext2D.prototype.fillText;
          const origMove = CanvasRenderingContext2D.prototype.moveTo;
          const origLine = CanvasRenderingContext2D.prototype.lineTo;
          const tickXs = [];
          let lastMove = null;
          CanvasRenderingContext2D.prototype.fillText = function (text, x, y, maxW) {
            if (this.canvas === cv && this.textAlign === 'center' && (x !== 0 || y !== 0)) {
              const tw = this.measureText(String(text)).width;
              calls.push({ text: String(text), left: x - tw / 2, right: x + tw / 2 });
            }
            return maxW !== undefined ? origFill.call(this, text, x, y, maxW) : origFill.call(this, text, x, y);
          };
          CanvasRenderingContext2D.prototype.moveTo = function (x, y) {
            if (this.canvas === cv) lastMove = [x, y];
            return origMove.call(this, x, y);
          };
          CanvasRenderingContext2D.prototype.lineTo = function (x, y) {
            if (this.canvas === cv && lastMove && x === lastMove[0] && Math.abs((y - lastMove[1]) - 3.5) < 0.01) {
              tickXs.push(x);
            }
            lastMove = null;
            return origLine.call(this, x, y);
          };
          try { target.renderNow(); } finally {
            CanvasRenderingContext2D.prototype.fillText = origFill;
            CanvasRenderingContext2D.prototype.moveTo = origMove;
            CanvasRenderingContext2D.prototype.lineTo = origLine;
          }
          let overlaps = 0;
          for (let i = 1; i < calls.length; i++) {
            if (calls[i].left < calls[i - 1].right + 2) overlaps += 1;
          }
          return {
            name,
            candidates: candidates.slice(),
            rendered: calls.map((c) => c.text),
            overlaps,
            clipped: calls.filter((c) => c.left < 0 || c.right > cw + 0.5).map((c) => c.text),
            tickXs,
          };
        };
        const out = [];
        // 1. 48h brush-zoomed 4d Flywheel plot at 375px (emits wide mdhm labels).
        const origX = pl.x;
        const zoomCands = [];
        pl.x = { ...origX, tickFormat: (val, span) => { const s = origX.tickFormat(val, span); if (s) zoomCands.push(s); return s; } };
        pl.setZoom({ x: [start, start + 48 * HOUR] }, false);
        zoomCands.length = 0;
        out.push(measure(pl, 'zoom-48h', zoomCands));
        // 2. 60h brush-zoomed 4d Flywheel plot at 375px (also 36h..71h mdhm range).
        pl.setZoom({ x: [start, start + 60 * HOUR] }, false);
        zoomCands.length = 0;
        out.push(measure(pl, 'zoom-60h', zoomCands));
        pl.setZoom(null, false);
        pl.x = origX;

        // 3. Dedicated narrow <imp-plot> forcing overlap (stride 2 on 5 wide labels) & adjacent-duplicate dedup.
        const probe = document.createElement('imp-plot');
        probe.style.width = '340px';
        probe.style.display = 'block';
        document.body.append(probe);
        try {
          const wideCands = [];
          probe.setProps({
            legend: false,
            x: { type: 'linear', domain: [0, 4], tickFormat: (val) => { const s = 'Dec 2' + val + ', 12:00'; wideCands.push(s); return s; } },
            y: { domain: [0, 4] },
            marks: [{ type: 'line', data: { x: [0, 1, 2, 3, 4], y: [1, 2, 3, 2, 1] } }],
          });
          wideCands.length = 0;
          out.push(measure(probe, 'wide-overlap', wideCands));

          const dupCands = [];
          probe.setProps({
            legend: false,
            x: { type: 'linear', domain: [0, 4], tickFormat: (val) => { const s = 'D' + Math.floor(val / 2); dupCands.push(s); return s; } },
            y: { domain: [0, 4] },
            marks: [{ type: 'line', data: { x: [0, 1, 2, 3, 4], y: [1, 2, 3, 2, 1] } }],
          });
          dupCands.length = 0;
          out.push(measure(probe, 'dup-adjacent', dupCands));
        } finally {
          probe.remove();
        }
        return out;
      `);
      for (const sc of strideAudit) {
        assert.ok(sc.rendered.length >= 2, `${sc.name}: must keep >=2 X ticks, got ${JSON.stringify(sc.rendered)} from ${JSON.stringify(sc.candidates)}`);
        assert.equal(sc.overlaps, 0, `${sc.name}: zero overlapping X ticks (${JSON.stringify(sc.rendered)})`);
        assert.deepEqual(sc.clipped, [], `${sc.name}: zero clipped X ticks`);
        assert.equal(new Set(sc.rendered).size, sc.rendered.length, `${sc.name}: unique X ticks (${JSON.stringify(sc.rendered)})`);
        if (sc.tickXs.length >= 3) {
          const step = sc.tickXs[1]! - sc.tickXs[0]!;
          for (let i = 2; i < sc.tickXs.length; i++) {
            assert.ok(Math.abs((sc.tickXs[i]! - sc.tickXs[i - 1]!) - step) <= 1.5, `${sc.name}: non-uniform tick spacing ${JSON.stringify(sc.tickXs)}`);
          }
        }
      }
      const wideCase = strideAudit.find((s) => s.name === 'wide-overlap')!;
      assert.ok(wideCase.rendered.length < wideCase.candidates.length, `wide-overlap must trigger striding (${JSON.stringify(wideCase)})`);
      assert.ok(
        [2, 3, 4].some((st) => JSON.stringify(wideCase.rendered) === JSON.stringify(wideCase.candidates.filter((_, i) => i % st === 0))),
        `wide-overlap must use a uniform stride (${JSON.stringify(wideCase)})`,
      );
      const dupCase = strideAudit.find((s) => s.name === 'dup-adjacent')!;
      assert.deepEqual(dupCase.rendered, ['D0', 'D1', 'D2'], `dup-adjacent must keep uniform stride-2 ticks (${JSON.stringify(dupCase)})`);
      // Restore normal mock data before the 4-viewport x 2-theme sweep.
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-controls imp-button')?.click();`);
      await new Promise((r) => setTimeout(r, 180));

      const viewports = [
        { width: 375, height: 812, mobile: true },
        { width: 443, height: 862, mobile: true },
        { width: 768, height: 1024, mobile: false },
        { width: 1440, height: 900, mobile: false },
      ];
      for (const pair of [
        { theme: 'default', colorScheme: 'light' },
        { theme: 'terminal-one-dark', colorScheme: 'dark' },
      ] as const) {
        await evalJs(cdp, `window.__fwCdp.themeMod.setUserPrefs(${JSON.stringify(pair)});`);
        const theme = `${pair.theme}/${pair.colorScheme}`;
        for (const vp of viewports) {
          await cdp.send('Emulation.setDeviceMetricsOverride', {
            width: vp.width,
            height: vp.height,
            deviceScaleFactor: vp.mobile ? 2 : 1,
            mobile: vp.mobile,
          });
          await new Promise((r) => setTimeout(r, 120));
          const geom = await evalJs<{
            overflowPx: number;
            chipCount: number;
            chipSingleRow: boolean;
            chipClipped: number;
            chipStripOverflow: number;
            navCount: number;
            clippedButtons: number;
            badgeOverlapPairs: number;
            has99Plus: boolean;
          }>(cdp, `
            const scroller = document.querySelector('imp-flywheel-view .fw-scroll');
            const overflowPx = scroller ? scroller.scrollWidth - scroller.clientWidth : 999;
            const strip = document.querySelector('imp-flywheel-view .fw-status-strip');
            const chips = Array.from(document.querySelectorAll('imp-flywheel-view .fw-status-tile'));
            const chipRects = chips.map((c) => c.getBoundingClientRect());
            const chipSingleRow = chipRects.length === 5 && chipRects.every((r) => Math.abs(r.top - chipRects[0].top) <= 1);
            const chipClipped = chips.filter((c) => {
              const lbl = c.querySelector('.fw-tile-label');
              const val = c.querySelector('.fw-tile-value');
              return (lbl && lbl.scrollWidth > lbl.clientWidth + 1) || (val && val.scrollWidth > val.clientWidth + 1);
            }).length;
            const chipStripOverflow = strip ? strip.scrollWidth - strip.clientWidth : 999;
            const navBar = document.querySelector('[data-widget="workbench.nav"]');
            const navBtns = navBar ? Array.from(navBar.querySelectorAll('button[data-slot-id]')) : [];
            const navRect = navBar ? navBar.getBoundingClientRect() : null;
            let clippedButtons = 0;
            for (const b of navBtns) {
              const r = b.getBoundingClientRect();
              if (!navRect || r.width < 16 || r.height < 16 || r.left < navRect.left - 1 || r.right > navRect.right + 1 || r.top < navRect.top - 1 || r.bottom > navRect.bottom + 1) {
                clippedButtons += 1;
              }
            }
            const badges = navBar
              ? Array.from(navBar.querySelectorAll('imp-badge'))
                  .map((el) => ({ el, r: el.getBoundingClientRect() }))
                  .filter((x) => x.r.width > 0 && x.r.height > 0)
              : [];
            let badgeOverlapPairs = 0;
            for (let i = 0; i < badges.length; i++) {
              for (let j = i + 1; j < badges.length; j++) {
                const a = badges[i].r;
                const b = badges[j].r;
                const ix = Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left));
                const iy = Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
                if (ix > 0.5 && iy > 0.5) badgeOverlapPairs += 1;
              }
            }
            const has99Plus = Array.from(document.querySelectorAll('[data-widget="workbench.nav"] [data-slot-id="tasks"] imp-badge')).some((e) => (e.textContent ?? '').includes('99+'));
            return { overflowPx, chipCount: chips.length, chipSingleRow, chipClipped, chipStripOverflow, navCount: navBtns.length, clippedButtons, badgeOverlapPairs, has99Plus };
          `);
          assert.ok(geom.overflowPx <= 0, `${theme} ${vp.width}x${vp.height} overflow=${geom.overflowPx}`);
          assert.equal(geom.chipCount, 5, `${theme} ${vp.width}x${vp.height} must render 5 top chips`);
          assert.equal(geom.chipSingleRow, true, `${theme} ${vp.width}x${vp.height} top chips must stay on one row`);
          assert.equal(geom.chipClipped, 0, `${theme} ${vp.width}x${vp.height} top chip labels/values must not clip`);
          assert.ok(geom.chipStripOverflow <= 1, `${theme} ${vp.width}x${vp.height} chip strip overflow=${geom.chipStripOverflow}`);
          assert.ok(geom.navCount >= 7, `${theme} ${vp.width}x${vp.height} expected >=7 nav slots, got ${geom.navCount}`);
          assert.equal(geom.clippedButtons, 0, `${theme} ${vp.width}x${vp.height} clipped nav buttons=${geom.clippedButtons}`);
          assert.equal(geom.badgeOverlapPairs, 0, `${theme} ${vp.width}x${vp.height} badge overlap pairs=${geom.badgeOverlapPairs}`);
          assert.equal(geom.has99Plus, true, `${theme} ${vp.width}x${vp.height} 99+ badge visible`);
        }
      }
    } finally {
      await cdp.close();
    }
  });

  it('keeps Flywheel filter popover bounded, undoable, and dismissible on mobile (375/443 + thread=) and desktop (1440)', async () => {
    if (!CHROME) return;
    const cdp = await openCdp(wsUrl);
    const waitFor = async (expr: string, label: string, timeoutMs = 6_000): Promise<void> => {
      const deadline = Date.now() + timeoutMs;
      while (Date.now() < deadline) {
        if (await evalJs<boolean>(cdp, `return Boolean(${expr});`)) return;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error(`timed out waiting for: ${label}`);
    };
    const tapSelector = async (sel: string): Promise<void> => {
      const pt = await evalJs<{ x: number; y: number; w: number; h: number } | null>(cdp, `
        const el = document.querySelector(${JSON.stringify(sel)});
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height };
      `);
      assert.ok(pt && pt.w > 0 && pt.h > 0, `tap target must be visible: ${sel}`);
      await cdp.send('Input.dispatchTouchEvent', {
        type: 'touchStart',
        touchPoints: [{ x: pt.x, y: pt.y, id: 1 }],
      });
      await cdp.send('Input.dispatchTouchEvent', {
        type: 'touchEnd',
        touchPoints: [],
      });
      await new Promise((r) => setTimeout(r, 120));
    };
    const pressEscape = async (): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await new Promise((r) => setTimeout(r, 100));
    };
    const measureFilterGeom = () => evalJs<{
      vw: number;
      vh: number;
      scrollOv: number;
      controlsOv: number;
      winOv: number;
      singleRow: boolean;
      toggleHidden: boolean;
      toggleExpanded: string | null;
      toggleHaspopup: string | null;
      toggleControlsMatch: boolean;
      toggleActive: boolean;
      toggleText: string;
      toggleInBounds: boolean;
      toggleLabelClipped: boolean;
      refreshInBounds: boolean;
      popOpen: boolean;
      popInBounds: boolean;
      popOvX: number;
      execVisible: boolean;
      srcVisible: boolean;
      colWrap: string[];
      smallTargets: Array<{ label: string; w: number; h: number }>;
      rawSelects: number;
      controlsRect: { left: number; right: number; width: number };
      toggleRect: { left: number; right: number; width: number; height: number };
      refreshRect: { left: number; right: number; width: number; height: number };
      popRect: { left: number; right: number; top: number; bottom: number; width: number; height: number } | null;
    }>(cdp, `
      const v = document.querySelector('imp-flywheel-view');
      const sc = v.querySelector('.fw-scroll');
      const wrap = v.querySelector('.fw-wrap');
      const controls = v.querySelector('.fw-controls');
      const win = v.querySelector('.fw-win-group');
      const toggle = v.querySelector('.fw-filter-toggle');
      const refresh = v.querySelector('.fw-refresh-btn');
      const pop = v.querySelector('imp-popover.fw-filter-popover');
      const execSec = v.querySelector('[aria-label="Executor filter"]');
      const srcSec = v.querySelector('[aria-label="Source filter"]');
      const wr = wrap.getBoundingClientRect();
      const cr = controls.getBoundingClientRect();
      const winR = win.getBoundingClientRect();
      const tr = toggle.getBoundingClientRect();
      const rr = refresh.getBoundingClientRect();
      const pr = pop ? pop.getBoundingClientRect() : null;
      const shell = document.querySelector('imp-shell');
      const safe = shell?.safeWorkRect?.value ?? { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
      const popOpen = Boolean(pop && pop.hasAttribute('open') && !pop.hidden && pr && pr.width > 0 && pr.height > 0);
      const isVis = (el) => Boolean(el && !el.hidden && !el.closest('[hidden]') && el.getBoundingClientRect().width > 0);
      const toggleLbl = toggle.querySelector('span');
      const targets = Array.from(controls.querySelectorAll('button, imp-button')).filter(isVis);
      const smallTargets = targets
        .map((el) => {
          const b = el.getBoundingClientRect();
          return { label: el.getAttribute('aria-label') || (el.textContent || '').trim(), w: Math.round(b.width), h: Math.round(b.height) };
        })
        .filter((t) => t.w < 44 || t.h < 44);
      const colWrap = Array.from(v.querySelectorAll('*'))
        .filter((e) => {
          const c = getComputedStyle(e);
          return (c.display === 'flex' || c.display === 'inline-flex') && c.flexDirection.startsWith('column') && c.flexWrap === 'wrap';
        })
        .map((e) => e.className);
      const mid = (r) => r.top + r.height / 2;
      return {
        vw: window.innerWidth,
        vh: window.innerHeight,
        scrollOv: sc.scrollWidth - sc.clientWidth,
        controlsOv: controls.scrollWidth - controls.clientWidth,
        winOv: win.scrollWidth - win.clientWidth,
        singleRow: Math.abs(mid(winR) - mid(rr)) <= 2 && (toggle.hidden || Math.abs(mid(winR) - mid(tr)) <= 2),
        toggleHidden: toggle.hidden,
        toggleExpanded: toggle.getAttribute('aria-expanded'),
        toggleHaspopup: toggle.getAttribute('aria-haspopup'),
        toggleControlsMatch: Boolean(pop && pop.id && toggle.getAttribute('aria-controls') === pop.id),
        toggleActive: toggle.getAttribute('data-active') === 'true',
        toggleText: (toggle.textContent || '').trim(),
        toggleInBounds: toggle.hidden || (tr.left >= wr.left - 0.5 && tr.right <= wr.right + 0.5 && tr.right <= rr.left + 0.5 && tr.left >= winR.right - 0.5),
        toggleLabelClipped: Boolean(!toggle.hidden && toggleLbl && toggleLbl.scrollWidth > toggleLbl.clientWidth + 1),
        refreshInBounds: rr.left >= wr.left - 0.5 && rr.right <= wr.right + 0.5,
        popOpen,
        popInBounds: Boolean(popOpen && pr && pr.left >= safe.left - 0.5 && pr.right <= safe.right + 0.5 && pr.top >= safe.top - 0.5 && pr.bottom <= safe.bottom + 0.5),
        popOvX: popOpen && pop ? pop.scrollWidth - pop.clientWidth : 0,
        execVisible: isVis(execSec),
        srcVisible: isVis(srcSec),
        colWrap,
        smallTargets,
        rawSelects: v.querySelectorAll('select').length,
        controlsRect: { left: Math.round(cr.left), right: Math.round(cr.right), width: Math.round(cr.width) },
        toggleRect: { left: Math.round(tr.left), right: Math.round(tr.right), width: Math.round(tr.width), height: Math.round(tr.height) },
        refreshRect: { left: Math.round(rr.left), right: Math.round(rr.right), width: Math.round(rr.width), height: Math.round(rr.height) },
        popRect: pr ? { left: Math.round(pr.left), right: Math.round(pr.right), top: Math.round(pr.top), bottom: Math.round(pr.bottom), width: Math.round(pr.width), height: Math.round(pr.height) } : null,
      };
    `);
    try {
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      mockTriageItems = makeMockTriageItems();
      mockScenario = 'many_sources_single_exec';

      // 1. Mobile 443x862 (terminal-one-dark) with ?view=flywheel&thread=... and 7 sources + 1 executor.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2.44, mobile: true });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      const threadId = 'msg-test-thread-42';
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=flywheel&thread=${threadId}&executor=all&source=all&window=24h` });
      await waitFor(`document.querySelector('imp-flywheel-view .fw-filter-toggle') && document.querySelectorAll('imp-flywheel-view .fw-triage-item').length >= 1`, 'mobile flywheel + triage ready');
      await evalJs(cdp, `window.__fwCdp.themeMod.setUserPrefs({ theme: 'terminal-one-dark', colorScheme: 'dark' });`);
      await new Promise((r) => setTimeout(r, 80));

      const before = await measureFilterGeom();
      assert.equal(before.toggleHidden, false);
      assert.equal(before.toggleExpanded, 'false');
      assert.equal(before.toggleActive, false);
      assert.equal(before.popOpen, false);
      assert.equal(before.scrollOv <= 0, true, `before overflow=${before.scrollOv}`);
      assert.deepEqual(before.colWrap, [], `no column+wrap flex containers before open: ${JSON.stringify(before.colWrap)}`);

      // Tap Filters: opens bounded Top-Layer popover, keeps Filters + Refresh in place, hides redundant 1-executor row.
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      const opened = await measureFilterGeom();
      assert.equal(opened.popOpen, true, 'tapping Filters opens <imp-popover>');
      assert.equal(opened.toggleExpanded, 'true');
      assert.equal(opened.toggleHaspopup, 'dialog');
      assert.equal(opened.toggleControlsMatch, true, 'aria-controls matches popover id');
      assert.ok(opened.scrollOv <= 0, `443x862 scroll overflow after tap: ${opened.scrollOv}`);
      assert.ok(opened.controlsOv <= 0, `443x862 controls overflow after tap: ${opened.controlsOv}`);
      assert.equal(opened.toggleInBounds, true, `Filters pushed out of bounds: ${JSON.stringify(opened.toggleRect)}`);
      assert.equal(opened.refreshInBounds, true, `Refresh pushed out of bounds: ${JSON.stringify(opened.refreshRect)}`);
      assert.equal(opened.singleRow, true, 'toolbar remains single-row when popover opens');
      assert.equal(opened.popInBounds, true, `popover out of safeWorkRect: ${JSON.stringify(opened.popRect)}`);
      assert.ok(opened.popOvX <= 0, `popover horizontal overflow: ${opened.popOvX}`);
      assert.equal(opened.execVisible, false, 'single inactive executor section is hidden');
      assert.equal(opened.srcVisible, true, 'multi-source section is visible');
      assert.deepEqual(opened.colWrap, [], `no column+wrap flex containers: ${JSON.stringify(opened.colWrap)}`);
      assert.deepEqual(opened.smallTargets, [], `mobile touch targets < 44px: ${JSON.stringify(opened.smallTargets)}`);
      assert.equal(opened.rawSelects, 0);

      // Re-tapping Filters dismisses cleanly without close-then-reopen bounce.
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      assert.equal((await measureFilterGeom()).popOpen, false, 're-tapping Filters closes popover');

      // 2. Multi-executor (stale dot) + 7 sources: select both, re-tap toggle-off, preserveDom, Escape, outside tap, Clear.
      mockScenario = 'many_sources';
      await tapSelector('imp-flywheel-view .fw-refresh-btn');
      await waitFor(`document.querySelector('imp-flywheel-view [data-executor="alpha"]')`, 'alpha executor loaded');
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      await tapSelector('imp-flywheel-view [data-executor="alpha"]');
      await waitFor(`location.search.includes('executor=alpha')`, 'executor=alpha in URL');
      await tapSelector('imp-flywheel-view [data-source="feedback"]');
      await waitFor(`location.search.includes('source=feedback')`, 'source=feedback in URL');

      // Check 375x812 and 443x862 with 2 active filters + stale dot + open popover.
      for (const vp of [{ width: 375, height: 812 }, { width: 443, height: 862 }] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 2, mobile: true });
        await new Promise((r) => setTimeout(r, 120));
        const g = await measureFilterGeom();
        assert.equal(g.popOpen, true, `${vp.width}x${vp.height} popover stays open`);
        assert.equal(g.toggleActive, true, `${vp.width}x${vp.height} toggle active`);
        assert.ok(g.toggleText.includes('2'), `${vp.width}x${vp.height} shows active count 2 (${g.toggleText})`);
        assert.ok(g.scrollOv <= 0, `${vp.width}x${vp.height} scrollOv=${g.scrollOv}`);
        assert.ok(g.controlsOv <= 0, `${vp.width}x${vp.height} controlsOv=${g.controlsOv}`);
        assert.ok(g.winOv <= 0, `${vp.width}x${vp.height} winOv=${g.winOv}`);
        assert.equal(g.singleRow, true, `${vp.width}x${vp.height} singleRow`);
        assert.equal(g.toggleInBounds, true, `${vp.width}x${vp.height} toggle=${JSON.stringify(g.toggleRect)} refresh=${JSON.stringify(g.refreshRect)}`);
        assert.equal(g.toggleLabelClipped, false, `${vp.width}x${vp.height} toggle label clipped`);
        assert.equal(g.refreshInBounds, true, `${vp.width}x${vp.height} refresh=${JSON.stringify(g.refreshRect)}`);
        assert.equal(g.popInBounds, true, `${vp.width}x${vp.height} pop=${JSON.stringify(g.popRect)}`);
        assert.ok(g.popOvX <= 0, `${vp.width}x${vp.height} popOvX=${g.popOvX}`);
        assert.equal(g.execVisible, true, `${vp.width}x${vp.height} execVisible`);
        assert.equal(g.srcVisible, true, `${vp.width}x${vp.height} srcVisible`);
        assert.deepEqual(g.smallTargets, [], `${vp.width}x${vp.height} smallTargets=${JSON.stringify(g.smallTargets)}`);
      }

      // Live SSE setState keeps open popover, chip DOM identity, and focus intact.
      const sseDash = makeMockDashboard('24h', 'alpha', 'feedback', 'many_sources', 2);
      const sseOpen = await evalJs<{ stayedOpen: boolean; sameBtn: boolean; keptFocus: boolean }>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        const btn = v.querySelector('[data-source="feedback"]');
        btn.focus();
        v.setState({ data: ${JSON.stringify({ ...sseDash, now_ms: sseDash.now_ms + 5_000 })}, loading: false });
        return {
          stayedOpen: Boolean(v.querySelector('imp-popover.fw-filter-popover')?.hasAttribute('open')),
          sameBtn: v.querySelector('[data-source="feedback"]') === btn,
          keptFocus: document.activeElement === btn,
        };
      `);
      assert.deepEqual(sseOpen, { stayedOpen: true, sameBtn: true, keptFocus: true });

      // Tapping [data-imp-preserve-overlays] keeps popover open; tapping outside dismisses it.
      const preservedOverlay = await evalJs<boolean>(cdp, `
        const probe = document.createElement('button');
        probe.setAttribute('data-imp-preserve-overlays', '');
        document.body.append(probe);
        probe.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, composed: true }));
        probe.remove();
        return Boolean(document.querySelector('imp-flywheel-view imp-popover.fw-filter-popover')?.hasAttribute('open'));
      `);
      assert.equal(preservedOverlay, true, '[data-imp-preserve-overlays] must keep filter popover open');

      await tapSelector('imp-flywheel-view .fw-pulse-card');
      assert.equal((await measureFilterGeom()).popOpen, false, 'outside tap dismisses filter popover');

      // Dismissed popover stays closed across live SSE refresh and tab round-trip while filters + thread= persist.
      await evalJs(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify({ ...sseDash, now_ms: sseDash.now_ms + 10_000 })}, loading: false });
        window.__fwCdp.mounted.navigateView('tasks');
      `);
      await new Promise((r) => setTimeout(r, 80));
      await evalJs(cdp, `window.__fwCdp.mounted.navigateView('flywheel');`);
      await new Promise((r) => setTimeout(r, 120));
      const afterReturn = await measureFilterGeom();
      assert.equal(afterReturn.popOpen, false, 'dismissed popover does not reopen on tab return');
      assert.equal(afterReturn.toggleActive, true, 'active filters stay applied on tab return');
      const returnSearch = await evalJs<string>(cdp, 'return location.search;');
      assert.ok(returnSearch.includes(`thread=${threadId}`) && returnSearch.includes('executor=alpha') && returnSearch.includes('source=feedback'), returnSearch);

      // Escape dismisses open popover and restores focus to toggle without dropping thread=.
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-filter-toggle').focus();`);
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      assert.equal((await measureFilterGeom()).popOpen, true);
      await pressEscape();
      const afterEsc = await evalJs<{ open: boolean; focusedToggle: boolean; search: string }>(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        return {
          open: Boolean(v.querySelector('imp-popover.fw-filter-popover')?.hasAttribute('open')),
          focusedToggle: document.activeElement === v.querySelector('.fw-filter-toggle'),
          search: location.search,
        };
      `);
      assert.equal(afterEsc.open, false, 'Escape dismisses filter popover');
      assert.equal(afterEsc.focusedToggle, true, 'Escape restores focus to Filters toggle');
      assert.ok(afterEsc.search.includes(`thread=${threadId}`), `Escape preserves thread= (${afterEsc.search})`);

      // Programmatic view switch while open closes popover so it never lingers on return.
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      assert.equal((await measureFilterGeom()).popOpen, true);
      await evalJs(cdp, `window.__fwCdp.mounted.navigateView('tasks');`);
      await new Promise((r) => setTimeout(r, 80));
      assert.equal(
        await evalJs<boolean>(cdp, `return Boolean(document.querySelector('imp-flywheel-view imp-popover.fw-filter-popover')?.hasAttribute('open'));`),
        false,
        'programmatic view leave closes filter popover',
      );
      await evalJs(cdp, `window.__fwCdp.mounted.navigateView('flywheel');`);
      await new Promise((r) => setTimeout(r, 80));

      // Re-tap active executor toggles it back to All; close button dismisses; Clear resets remaining + dismisses.
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      await tapSelector('imp-flywheel-view [data-executor="alpha"]');
      await waitFor(`!location.search.includes('executor=')`, 're-tap alpha clears executor=');
      await tapSelector('imp-flywheel-view .fw-filter-close');
      assert.equal((await measureFilterGeom()).popOpen, false, 'close (×) button dismisses popover');

      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      await tapSelector('imp-flywheel-view .fw-filter-clear');
      await waitFor(
        `!location.search.includes('source=') && !document.querySelector('imp-flywheel-view .fw-filter-toggle')?.hasAttribute('data-active')`,
        'Clear removes source=',
      );
      const afterClear = await measureFilterGeom();
      assert.equal(afterClear.popOpen, false, 'Clear dismisses popover');
      assert.equal(afterClear.toggleActive, false, 'Clear resets active indicator');
      assert.equal(
        await evalJs<boolean>(cdp, `return document.activeElement === document.querySelector('imp-flywheel-view .fw-filter-toggle');`),
        true,
        'Clear restores focus to Filters toggle',
      );

      // Window reset (7d -> 24h omits window=), cleared persistence across tab return, and stage filter Escape clear.
      await tapSelector('imp-flywheel-view [data-window="7d"]');
      await waitFor(`location.search.includes('window=7d')`, 'window=7d set');
      await tapSelector('imp-flywheel-view [data-window="24h"]');
      await waitFor(`!location.search.includes('window=')`, 'window=24h clears window= param');
      await evalJs(cdp, `window.__fwCdp.mounted.navigateView('tasks');`);
      await new Promise((r) => setTimeout(r, 60));
      await evalJs(cdp, `window.__fwCdp.mounted.navigateView('flywheel');`);
      await new Promise((r) => setTimeout(r, 80));
      const clearedReturnSearch = await evalJs<string>(cdp, 'return location.search;');
      assert.ok(
        clearedReturnSearch.includes(`thread=${threadId}`)
          && !clearedReturnSearch.includes('executor=')
          && !clearedReturnSearch.includes('source=')
          && !clearedReturnSearch.includes('window='),
        `cleared filters stay cleared across tab return with thread= intact (${clearedReturnSearch})`,
      );

      await evalJs(cdp, `
        const tile = document.querySelector('imp-flywheel-view .fw-status-tile[data-stage="queued"]');
        tile.focus();
        tile.click();
      `);
      assert.equal(await evalJs<string | null>(cdp, `return document.querySelector('imp-flywheel-view .fw-status-tile[data-stage="queued"]')?.getAttribute('aria-pressed');`), 'true');
      await pressEscape();
      assert.equal(await evalJs<string | null>(cdp, `return document.querySelector('imp-flywheel-view .fw-status-tile[data-stage="queued"]')?.getAttribute('aria-pressed');`), 'false', 'Escape clears focused stage filter');

      // 3. Deep-link unknown ?scope=legacy + ?executor=ALL when backend returns empty executors/sources.
      mockScenario = 'no_sources';
      await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/?view=flywheel&thread=${threadId}&executor=ALL&scope=legacy` });
      await waitFor(`document.querySelector('imp-flywheel-view [data-source="legacy"]')`, 'unknown legacy scope chip rendered');
      const legacyClosed = await measureFilterGeom();
      assert.equal(legacyClosed.popOpen, false, 'deep-linked active filter starts collapsed');
      assert.equal(legacyClosed.toggleActive, true);
      assert.ok(legacyClosed.toggleText.includes('1'), `executor=ALL normalized, only scope=legacy active (${legacyClosed.toggleText})`);
      await tapSelector('imp-flywheel-view .fw-filter-toggle');
      assert.equal(await evalJs<string | null>(cdp, `return document.querySelector('imp-flywheel-view [data-source="legacy"]')?.getAttribute('aria-pressed');`), 'true');
      await tapSelector('imp-flywheel-view .fw-filter-clear');
      await waitFor(`!location.search.includes('scope=') && !location.search.includes('source=') && !location.search.includes('executor=')`, 'legacy scope cleared');
      await waitFor(`document.querySelector('imp-flywheel-view .fw-filter-toggle')?.hidden === true`, 'toggle hides when 0 choices remain');
      assert.equal((await measureFilterGeom()).popOpen, false);

      // 4. Desktop 1440x900: open popover, select source, select All sources, use inline Clear, 0px overflow.
      mockScenario = 'many_sources';
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-refresh-btn')?.click();`);
      await waitFor(`document.querySelector('imp-flywheel-view [data-source="github_prs"]')`, 'desktop many_sources loaded');
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-filter-toggle')?.click();`);
      await new Promise((r) => setTimeout(r, 100));
      const deskOpen = await measureFilterGeom();
      assert.equal(deskOpen.popOpen, true);
      assert.equal(deskOpen.popInBounds, true, `desktop pop=${JSON.stringify(deskOpen.popRect)}`);
      assert.equal(deskOpen.singleRow, true);
      assert.ok(deskOpen.scrollOv <= 0 && deskOpen.controlsOv <= 0 && deskOpen.popOvX <= 0);
      await evalJs(cdp, `document.querySelector('imp-flywheel-view [data-source="github_prs"]')?.click();`);
      await waitFor(
        `location.search.includes('source=github_prs') && document.querySelector('imp-flywheel-view [data-source="github_prs"]')?.getAttribute('aria-pressed') === 'true'`,
        'desktop source selected',
      );
      await evalJs(cdp, `document.querySelector('imp-flywheel-view [data-source="all"]')?.click();`);
      await waitFor(
        `!location.search.includes('source=') && document.querySelector('imp-flywheel-view [data-source="all"]')?.getAttribute('aria-pressed') === 'true'`,
        'desktop All sources resets',
      );
      await evalJs(cdp, `document.querySelector('imp-flywheel-view [data-source="shift_left"]')?.click();`);
      await waitFor(
        `location.search.includes('source=shift_left') && document.querySelector('imp-flywheel-view .fw-filter-clear-inline')?.hidden === false`,
        'desktop shift_left selected',
      );
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-filter-clear-inline')?.click();`);
      await waitFor(
        `!location.search.includes('source=') && !document.querySelector('imp-flywheel-view .fw-filter-toggle')?.hasAttribute('data-active') && !document.querySelector('imp-flywheel-view .fw-refresh-btn')?.hasAttribute('data-syncing')`,
        'desktop inline Clear resets and settles',
      );
      assert.equal((await measureFilterGeom()).popOpen, false, 'desktop inline Clear closes popover');

      // Choices dropping to 0 while open closes popover without orphaning or stranding focus.
      mockScenario = 'empty';
      await evalJs(cdp, `document.querySelector('imp-flywheel-view .fw-filter-toggle')?.click();`);
      await waitFor(
        `document.querySelector('imp-flywheel-view imp-popover.fw-filter-popover')?.hasAttribute('open')`,
        'popover reopened before empty snapshot',
      );
      await evalJs(cdp, `
        const v = document.querySelector('imp-flywheel-view');
        v.setState({ data: ${JSON.stringify(makeMockDashboard('24h', 'all', 'all', 'empty', 0))}, loading: false });
      `);
      await new Promise((r) => setTimeout(r, 80));
      const dropped = await measureFilterGeom();
      assert.equal(dropped.toggleHidden, true);
      assert.equal(dropped.popOpen, false);
      assert.equal(
        await evalJs<boolean>(cdp, `return Boolean(document.activeElement && !document.activeElement.closest('[hidden]'));`),
        true,
        'focus is not stranded inside hidden toggle or popover',
      );
      assert.deepEqual(await evalJs<unknown[]>(cdp, 'return window.__fwCdpErrors || [];'), [], 'zero runtime errors');
    } finally {
      mockScenario = 'normal';
      await cdp.close();
    }
  });
});
