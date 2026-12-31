// Real headless Chrome CDP E2E suite for SP-1 spotty-network outbox-first writes & immediate (0 ms) Pending
// status (specs/offline.md).
// Exercises compiled dist/ bundles, real createStoreTransport (/api/commit + /api/ops/{client_op_id}),
// real partitioned IndexedDB, Web Locks, and Page.reload at 1440x900 and 443x862 across:
//   - healthy, 2s-delayed, black-holed, 503, dropped-ack-after-commit, mid-flush-reload, and hard-offline
//   - Chat (full + compact + reply + staged blob.upload), reactions, channels, Tasks (board/detail/create/
//     update/decide/defer/proposal), Feedback (real dialog), Flywheel triage, and #pane-topbar Sync & Queue
//   - 0 ms frame-0 Pending (zero grace delay), 0 UI stall, 0 duplicate commits, 0 lost writes across reload,
//     CLS <= 0.01, row height stability/density, 0px overflow, CAS/unknown Needs review (Keep mine,
//     Take server, Edit & retry, Check status), Undo (cancel queued + inverse when sent), quiet read markers,
//     one-way online-only gating, and sign-out/principal/store isolation.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { type IncomingMessage, type ServerResponse, createServer } from 'node:http';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from './craft_tier_a.ts';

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
  if (clean.startsWith('/dist/')) return resolve(REPO_ROOT, 'clients/web/dist', clean.slice(6));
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
  if (clean.startsWith('/flywheel/')) {
    const rest = clean.slice(10);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/flywheel/ui', rest) : resolve(REPO_ROOT, 'packages/flywheel/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

async function readRaw(req: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  return Buffer.concat(chunks);
}

const HTML = `<!doctype html><html lang="en" data-theme="default" data-motion="reduce"><head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta name="imp-instance-id" content="inst_sp1_a" />
<link rel="icon" href="data:," />
<link rel="stylesheet" href="/dist/theme.css" />
<link rel="stylesheet" href="/dist/boot.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/avatar.css" />
<link rel="stylesheet" href="/components/badge.css" />
<link rel="stylesheet" href="/components/button.css" />
<link rel="stylesheet" href="/components/callout.css" />
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/decision_card.css" />
<link rel="stylesheet" href="/components/drawer.css" />
<link rel="stylesheet" href="/components/feed.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/markdown.css" />
<link rel="stylesheet" href="/components/message.css" />
<link rel="stylesheet" href="/components/popover.css" />
<link rel="stylesheet" href="/components/row.css" />
<link rel="stylesheet" href="/components/scroll.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/sheet.css" />
<link rel="stylesheet" href="/components/stack.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/toast.css" />
<link rel="stylesheet" href="/components/tooltip.css" />
<link rel="stylesheet" href="/workbench/shell.css" />
<link rel="stylesheet" href="/workbench/topbar.css" />
<link rel="stylesheet" href="/workbench/feedback.css" />
<link rel="stylesheet" href="/swarm/feed.css" />
<link rel="stylesheet" href="/swarm/reactions.css" />
<link rel="stylesheet" href="/tasks/tasks.css" />
<link rel="stylesheet" href="/flywheel/flywheel.css" />
<style>
  html, body { margin: 0; padding: 0; width: 100%; background: var(--imp-surface-1); color: var(--imp-fg); overflow-x: clip; }
  #app { display: flex; flex-direction: column; width: 100%; min-height: 100vh; }
  #pane-topbar { width: 100%; position: relative; }
  .sp1-pane { width: 100%; box-sizing: border-box; }
  #sp1-feed { height: 220px; display: flex; }
  #sp1-board { min-height: 180px; }
  #sp1-detail { min-height: 140px; }
  #sp1-fw { height: 260px; }
</style>
<script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
</head><body><div id="app"></div><script type="module">
import * as idbMod from '/core/idb.js';
import * as stateMod from '/core/state.js';
import * as storeMod from '/core/host/store.js';
import * as swMod from '/core/sw.js';
import * as memMod from '/core/transports/memory.js';
import * as reactive from '/core/reactive.js';
import * as clientMod from '/core/host/client.js';
import * as dispatchMod from '/core/dispatch.js';
import * as doorsMod from '/core/doors.js';
import * as widgetsMod from '/core/widgets.js';
import * as themeMod from '/theme/index.js';
import * as wb from '/workbench/index.js';
import * as wbOmnibox from '/workbench/omnibox.js';
import * as wbFeedback from '/workbench/feedback.js';
import * as swarm from '/swarm/index.js';
import * as swarmBus from '/swarm/bus.js';
import * as swarmCh from '/swarm/channels.js';
import * as swarmMsg from '/swarm/message_body.js';
import * as swarmOutbox from '/swarm/outbox.js';
import * as swarmRx from '/swarm/reactions.js';
import * as tasks from '/tasks/index.js';
import * as tasksDetail from '/tasks/tasks_detail.js';
import * as fw from '/flywheel/index.js';
window.__sp1Nonce = Math.random().toString(36).slice(2) + ':' + Date.now();
window.__sp1 = {
  idbMod, stateMod, storeMod, swMod, memMod, reactive, clientMod, dispatchMod, doorsMod, widgetsMod, themeMod,
  wb, wbOmnibox, wbFeedback, swarm, swarmBus, swarmCh, swarmMsg, swarmOutbox, swarmRx, tasks, tasksDetail, fw,
};
</script></body></html>`;

type OpFault =
  | { kind: 'delay'; ms: number }
  | { kind: 'blackhole' }
  | { kind: 'drop-ack' }
  | { kind: '503'; retryAfter?: string }
  | { kind: 'hold'; key: string };

interface SimTask {
  id: string;
  title: string;
  summary: string;
  status: string;
  priority: number;
  tags: string[];
  version: number;
  updated_at: number;
  deferred_until_ms?: number | null;
  decision?: Record<string, unknown> | null;
  attention?: Record<string, unknown> | null;
  attention_reason?: string | null;
}

interface SimBinding {
  binding_id: string;
  title: string;
  status: 'pending' | 'deferred' | 'rejected' | 'accepted';
  rev: string;
}

interface SimState {
  seq: number;
  opFaults: Map<string, OpFault[]>;
  pathFaults: Map<string, OpFault[]>;
  probeOverrides: Map<string, 'unknown' | 'pending' | 'not_found'>;
  committedOps: Map<string, { seq: number; outcome: Record<string, unknown> }>;
  attempts: Map<string, number>;
  probes: string[];
  order: string[];
  abortedOps: string[];
  held: Map<string, () => void>;
  openHung: Set<ServerResponse>;
  tasks: Map<string, SimTask>;
  proposals: Array<Record<string, unknown>>;
  channels: Map<string, { id: string; description: string; version: number }>;
  bindings: SimBinding[];
  feedbacks: Array<{ clientOpId: string; title: string }>;
  fwPosts: Array<{ bindingId: string; action: string; clientOpId: string; expectedRevision: string }>;
  logoutHits: string[];
  forceProposal403: Set<string>;
}

function createSim(): SimState {
  const now = Date.now();
  return {
    seq: 1,
    opFaults: new Map(),
    pathFaults: new Map(),
    probeOverrides: new Map(),
    committedOps: new Map(),
    attempts: new Map(),
    probes: [],
    order: [],
    abortedOps: [],
    held: new Map(),
    openHung: new Set(),
    tasks: new Map<string, SimTask>([
      ['t-1', { id: 't-1', title: 'Alpha task', summary: '', status: 'in_progress', priority: 2, tags: ['task', 'status:in_progress'], version: 1, updated_at: now - 5_000 }],
      ['t-cas-keep', { id: 't-cas-keep', title: 'Server keep v5', summary: '', status: 'in_progress', priority: 2, tags: ['task', 'status:in_progress'], version: 5, updated_at: now - 4_000 }],
      ['t-cas-take', { id: 't-cas-take', title: 'Server take v4', summary: '', status: 'in_progress', priority: 2, tags: ['task', 'status:in_progress'], version: 4, updated_at: now - 3_000 }],
      ['t-dec', {
        id: 't-dec', title: 'Choose rollout', summary: '', status: 'needs_decision', priority: 1,
        tags: ['task', 'status:needs_decision'], version: 1, updated_at: now - 2_000,
        decision: { id: 'd-1', prompt: 'Proceed?', resume_status: 'in_progress' },
        attention: { reason: 'decision', label: 'Decision needed' }, attention_reason: 'decision',
      }],
    ]),
    proposals: [
      { id: 'prop-1', title: 'Group spotty items', area: null, rule: 'cluster', member_ids: [], members: [], node_version: 1, updated_at: now - 1_000 },
      { id: 'prop-fail', title: 'Locked proposal', area: null, rule: 'cluster', member_ids: [], members: [], node_version: 1, updated_at: now - 1_000 },
    ],
    channels: new Map([
      ['ch-edit', { id: 'ch-edit', description: 'server topic v3', version: 3 }],
    ]),
    bindings: [
      { binding_id: 'bind-1', title: 'Trim idle retry jitter', status: 'pending', rev: 'rv-1' },
      { binding_id: 'bind-2', title: 'Tighten cache sweep', status: 'pending', rev: 'rv-2' },
      { binding_id: 'bind-3', title: 'Prune stale marker', status: 'pending', rev: 'rv-3' },
    ],
    feedbacks: [],
    fwPosts: [],
    logoutHits: [],
    forceProposal403: new Set(['prop-fail']),
  };
}

function buildFwDashboard(sim: SimState) {
  const now = Date.now();
  const pending = sim.bindings.filter((b) => b.status === 'pending');
  const attention = pending.map((b) => ({
    subject: `binding:${b.binding_id}`,
    kind: 'triage',
    severity: 'action_needed',
    priority: 1,
    title: b.title,
    detail: 'Suite verify-fast',
    blocks_count: 0,
    binding_id: b.binding_id,
    expected_revision: b.rev,
    suite_id: 'verify-fast',
    age_ms: 60_000,
    primary_action: 'accept_triage',
  }));
  return {
    window: '24h',
    window_ms: 86_400_000,
    now_ms: now,
    snapshot_gen: sim.seq,
    warming: false,
    executor: 'all',
    source: 'all',
    filters: { executor: 'all', source: 'all' },
    summary: {
      active_wip: 1, queued: 0, ready: 0, dag_waiting: 0, attention_blocked: 0, stopped: 0,
      working: 1, in_review: 0, in_flight: 1, workers_active: 1, workers_max: 4, reviewers_active: 0,
      approved: 0, approved_waiting: 0, submitted: 0, submitted_promoting: 0, blocked: 0,
      landed_in_window: 1, landed_today: 1, changes_per_hr: 0.1, rolling_1h_rate: 0,
      closed_no_change_in_window: 0, pending_triage_count: pending.length,
      live_promoted_rev: 10, last_promoted_binary_rev: 10, promoting_target_tip: null,
      median_cycle_ms: 60_000, p90_cycle_ms: 60_000, bottleneck_stage: null, bottleneck_label: null,
    },
    stages: [],
    pressure_series: { bucket_ms: 7_200_000, buckets: [] },
    throughput_series: { bucket_ms: 7_200_000, buckets: [] },
    executors: [{ id: 'impromptu', label: 'Impromptu', active: 1, blocked: 0, landed_in_window: 1, median_cycle_ms: 60_000 }],
    sources: [{ id: 'health', label: 'Health', active: 1, blocked: 0, landed_in_window: 1 }],
    merge_train: {
      merges_in_window: 1, success_rate: 1, rollback_count: 0, conflict_count: 0,
      queue_depth: 0, pending_promotions: 0, promoted_rev: 10, submit_status: 'ok',
      promote_status: 'ok', canary_phase: 'idle',
    },
    verdict: {
      state: pending.length > 0 ? 'needs_you' : 'healthy_idle',
      severity: pending.length > 0 ? 'action_needed' : 'none',
      needs_you_count: pending.length, blocking_count: 0, auto_fixing_count: 0,
      live_promoted_rev: 10, last_promoted_binary_rev: 10,
      headline: pending.length > 0 ? `${pending.length} need you` : 'All clear',
    },
    attention_items: attention,
    attention_items_total: attention.length,
    auto_fixing: [],
    auto_fixing_total: 0,
    triage_counts: {
      pending: pending.length, fixing: 0,
      snoozed: sim.bindings.filter((b) => b.status === 'deferred').length,
      dismissed: sim.bindings.filter((b) => b.status === 'rejected').length,
    },
    lane_health: {
      dispatch: { state: 'running', paused: false, active_count: 1, ready_count: 0, parked_count: 0 },
      circuit_breaker: { state: 'closed', label: 'Closed', circuit_open: false, external_pause_active: false, paused: false, consecutive_failures: 0, threshold: 3, parked_count: 0, parked_items: [] },
      submit_lane: { state: 'ok', paused: false, queued: 0, last_error: null },
      promote_lane: { state: 'ok', paused: false, promoting: 0, live_promoted_rev: 10, target_tip: null, blocked_culprit_rev: null, last_error: null },
    },
    items: [],
  };
}

function taskToNode(t: SimTask) {
  return {
    id: t.id,
    tags: t.tags,
    owner: 'human:alice',
    body: { title: t.title, summary: t.summary, status: t.status, priority: t.priority },
    version: t.version,
    updated_at: t.updated_at,
  };
}

describe('SP-1 spotty-network outbox-first & immediate (0 ms) Pending CDP', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let userDataDir = '';
  let origin = '';
  let cdpSeq = 0;
  const pendingCdp = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];
  let sim = createSim();

  const closeHung = () => {
    for (const fn of sim.held.values()) fn();
    sim.held.clear();
    for (const r of sim.openHung) {
      if (!r.destroyed) r.destroy();
    }
    sim.openHung.clear();
  };

  const resetSim = () => {
    closeHung();
    sim = createSim();
  };

  const send = <T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T> =>
    new Promise((res, rej) => {
      const id = ++cdpSeq;
      pendingCdp.set(id, { res: res as (v: unknown) => void, rej });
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

  let navSeq = 0;
  const waitReady = async (prevNonce = '', wantNav = ''): Promise<void> => {
    for (let i = 0; i < 300; i++) {
      const ok = await evalJs<boolean>(
        `Boolean(window.__sp1) && window.__sp1Nonce !== ${JSON.stringify(prevNonce)} && (${JSON.stringify(wantNav)} === '' || location.search === ${JSON.stringify(wantNav)})`,
      ).catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.fail(`timed out waiting for window.__sp1 (errors: ${errors.join('; ')})`);
  };
  const navigateFresh = async (): Promise<void> => {
    const prev = await evalJs<string>('String(window.__sp1Nonce ?? "")').catch(() => '');
    const q = `?nav=${++navSeq}`;
    await send('Page.navigate', { url: `${origin}/${q}` });
    await waitReady(prev, q);
  };

  const waitUntil = async (pred: () => boolean | Promise<boolean>, label: string, timeoutMs = 8_000): Promise<void> => {
    const dl = Date.now() + timeoutMs;
    while (!(await pred())) {
      if (Date.now() >= dl) assert.fail(`timed out waiting for: ${label}`);
      await new Promise((r) => setTimeout(r, 20));
    }
  };

  const popFault = (opId: string, method: string, path: string): OpFault | undefined => {
    const byOp = opId ? sim.opFaults.get(opId) : undefined;
    if (byOp && byOp.length > 0) return byOp.shift();
    const byPath = sim.pathFaults.get(`${method} ${path}`);
    if (byPath && byPath.length > 0) return byPath.shift();
    return undefined;
  };

  const hangResponse = (req: IncomingMessage, res: ServerResponse, opId: string) => {
    sim.openHung.add(res);
    const onClose = () => {
      sim.openHung.delete(res);
      if (opId && !res.writableEnded) sim.abortedOps.push(opId);
    };
    req.once('close', onClose);
    res.once('close', onClose);
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const method = (req.method ?? 'GET').toUpperCase();
      const json = (code: number, body: unknown, headers?: Record<string, string>) => {
        if (res.destroyed || res.writableEnded) return;
        res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store', ...headers });
        res.end(JSON.stringify(body));
      };
      const applyPreFault = async (opId: string, fault: OpFault | undefined): Promise<'continue' | 'stop' | 'drop-ack'> => {
        if (!fault) return 'continue';
        if (fault.kind === '503') {
          json(503, { ok: false, error: 'Service unavailable' }, fault.retryAfter ? { 'retry-after': fault.retryAfter } : undefined);
          return 'stop';
        }
        if (fault.kind === 'blackhole') {
          hangResponse(req, res, opId);
          return 'stop';
        }
        if (fault.kind === 'delay') {
          await new Promise((r) => setTimeout(r, fault.ms));
          return res.destroyed ? 'stop' : 'continue';
        }
        if (fault.kind === 'hold') {
          await new Promise<void>((r) => sim.held.set(fault.key, r));
          return res.destroyed ? 'stop' : 'continue';
        }
        return 'drop-ack';
      };

      if (path === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-store' });
        res.end(HTML);
        return;
      }
      if (path === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      if (path === '/api/auth/logout' && method === 'POST') {
        sim.logoutHits.push(u.searchParams.get('mode') ?? 'online');
        return json(200, { ok: true });
      }
      if (path.startsWith('/api/ops/') && method === 'GET') {
        const opId = decodeURIComponent(path.slice('/api/ops/'.length));
        sim.probes.push(opId);
        const ov = sim.probeOverrides.get(opId);
        if (ov === 'not_found') return json(404, { ok: false, status: 'not_found' });
        if (ov) return json(200, { status: ov });
        const hit = sim.committedOps.get(opId);
        if (hit) return json(200, { status: 'committed', seq: hit.seq, outcome: hit.outcome });
        return json(404, { ok: false, status: 'not_found' });
      }
      if (path === '/api/blobs' && method === 'POST') {
        const raw = await readRaw(req);
        const id = createHash('sha256').update(raw).digest('hex');
        const step = await applyPreFault(`blob:${id}`, popFault(`blob:${id}`, method, path));
        if (step !== 'continue') return;
        sim.order.push(`blob:${id}`);
        return json(201, { ok: true, id, filename: u.searchParams.get('filename') ?? 'file', mime: req.headers['content-type'] ?? 'application/octet-stream', size_bytes: raw.byteLength });
      }
      if (path === '/api/commit' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const prev = sim.committedOps.get(opId);
        if (prev) return json(200, { ...prev.outcome, deduped: true });
        const seq = ++sim.seq;
        const outcome = { ok: true, head_seq: seq, client_op_id: opId };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`commit:${opId}`);
        if (step === 'drop-ack') {
          hangResponse(req, res, opId);
          return;
        }
        return json(200, outcome);
      }
      if (path === '/api/channels' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const name = String(body['name'] ?? '');
        const desc = String(body['description'] ?? '');
        const seq = ++sim.seq;
        sim.channels.set(name, { id: name, description: desc, version: 1 });
        const outcome = { ok: true, seq, channel: { id: name, label: name, description: desc, source: 'user', editable: true, version: 1, created_at: Date.now(), updated_at: Date.now() } };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`ch.create:${name}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(201, outcome);
      }
      if (path.startsWith('/api/channels/') && method === 'GET') {
        const id = decodeURIComponent(path.slice('/api/channels/'.length));
        const ch = sim.channels.get(id);
        if (!ch) return json(404, { ok: false, error: 'not found' });
        return json(200, { ok: true, channel: { id: ch.id, label: ch.id, description: ch.description, source: 'user', editable: true, version: ch.version, created_at: 1, updated_at: 2 } });
      }
      if (path.startsWith('/api/channels/') && method === 'PATCH') {
        const id = decodeURIComponent(path.slice('/api/channels/'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const ch = sim.channels.get(id) ?? { id, description: '', version: 1 };
        const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
        if (exp !== undefined && exp !== ch.version) {
          return json(409, { ok: false, code: 'E_CAS_CONFLICT', error: `expected ${exp}, got ${ch.version}`, server_version: ch.version });
        }
        ch.description = String(body['description'] ?? '');
        ch.version += 1;
        sim.channels.set(id, ch);
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, channel: { id: ch.id, label: ch.id, description: ch.description, source: 'user', editable: true, version: ch.version, created_at: 1, updated_at: Date.now() }, previous_id: id, renamed: false, changed: true };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`ch.update:${id}:${ch.description}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(200, outcome);
      }
      if (path === '/api/feedback' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const prev = sim.committedOps.get(opId);
        if (prev) return json(200, { ...prev.outcome, deduped: true });
        const seq = ++sim.seq;
        sim.feedbacks.push({ clientOpId: opId, title: String(body['title'] ?? '') });
        const outcome = { ok: true, seq, id: `fb-${sim.feedbacks.length}`, client_op_id: opId };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`feedback:${opId}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(201, outcome);
      }
      if (path === '/api/tasks/summary' && method === 'GET') {
        return json(200, { ok: true, count: 1, hidden: false, preset: 'needs_decision', tone: 'warn', cap: 99, total: sim.tasks.size, proposal_count: sim.proposals.length });
      }
      if (path === '/api/tasks/pipeline' && method === 'GET') {
        const list = [...sim.tasks.values()];
        const toStage = (st: string) => (
          st === 'in_progress' ? 'working'
            : st === 'in_review' ? 'in_review'
              : st === 'approved' ? 'approved'
                : st === 'done' ? 'landed'
                  : 'queued'
        );
        const items = list.map((t) => ({
          id: t.id,
          title: t.title,
          stage: toStage(t.status),
          raw_status: t.status,
          status: t.status,
          priority: t.priority,
          tags: t.tags,
        }));
        const working = items.filter((i) => i.stage === 'working').length;
        const queued = items.filter((i) => i.stage === 'queued').length;
        return json(200, {
          ok: true,
          store_id: 'default',
          window: '24h',
          now_ms: Date.now(),
          summary: { active_wip: working + queued, queued, working, in_review: 0, in_flight: working, approved: 0, submitted: 0, landed_in_window: 0 },
          stages: [],
          lane_health: {},
          items,
        });
      }
      if (path === '/api/tasks' && method === 'GET') {
        const list = [...sim.tasks.values()];
        return json(200, { ok: true, store_id: 'default', tasks: list, total: list.length, next_cursor_ts: null, next_cursor_id: null, proposals: sim.proposals, dag_epoch: sim.seq });
      }
      if (path === '/api/tasks' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const id = String(body['id'] ?? `t-${sim.seq + 1}`);
        const task: SimTask = {
          id, title: String(body['title'] ?? ''), summary: String(body['summary'] ?? ''),
          status: String(body['status'] ?? 'in_progress'), priority: Number(body['priority'] ?? 2),
          tags: ['task', `status:${String(body['status'] ?? 'in_progress')}`], version: 1, updated_at: Date.now(),
        };
        sim.tasks.set(id, task);
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, created: true, task };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`task.create:${id}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(201, outcome);
      }
      if (path.startsWith('/api/tasks/proposals/') && path.endsWith('/resolve') && method === 'POST') {
        const id = decodeURIComponent(path.slice('/api/tasks/proposals/'.length, -'/resolve'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        if (sim.forceProposal403.has(id)) return json(403, { ok: false, error: 'forbidden' });
        sim.proposals = sim.proposals.filter((p) => p['id'] !== id);
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, proposal_id: id, deferred_until_ms: body['deferred_until_ms'] };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`task.prop:${id}:${String(body['action'])}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(200, outcome);
      }
      if (path.startsWith('/api/tasks/') && path.endsWith('/decide') && method === 'POST') {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length, -'/decide'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const t = sim.tasks.get(id);
        if (t) { t.status = 'in_progress'; t.decision = null; t.attention = null; t.attention_reason = null; t.version += 1; t.updated_at = Date.now(); }
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, task: t };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`task.decide:${id}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(200, outcome);
      }
      if (path.startsWith('/api/tasks/') && path.endsWith('/link') && method === 'POST') {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length, -'/link'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, task: sim.tasks.get(id) };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`task.link:${id}`);
        return json(200, outcome);
      }
      if (path.startsWith('/api/tasks/') && method === 'PATCH') {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const t = sim.tasks.get(id);
        if (!t) return json(404, { ok: false, error: 'not found' });
        const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
        if (exp !== undefined && exp !== t.version) {
          return json(409, {
            ok: false, code: 'E_CAS_CONFLICT', error: `expected ${exp}, got ${t.version}`,
            server_version: t.version, server_record: taskToNode(t),
          });
        }
        if (typeof body['title'] === 'string') t.title = body['title'];
        if (typeof body['priority'] === 'number') t.priority = body['priority'];
        if (typeof body['status'] === 'string') { t.status = body['status']; t.tags = ['task', `status:${t.status}`]; }
        if (typeof body['deferred_until_ms'] === 'number') {
          t.deferred_until_ms = body['deferred_until_ms'] > 0 ? body['deferred_until_ms'] : null;
          if (t.deferred_until_ms) { t.attention = null; t.attention_reason = null; }
        }
        t.version += 1;
        t.updated_at = Date.now();
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, node_version: t.version, task: t };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`task.update:${id}:${t.title}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(200, outcome);
      }
      if (path.startsWith('/api/tasks/') && method === 'GET') {
        const id = decodeURIComponent(path.slice('/api/tasks/'.length));
        const t = sim.tasks.get(id);
        if (!t) return json(404, { ok: false, error: 'not found' });
        return json(200, { ok: true, store_id: 'default', task: t, ancestors: [], children: [], origins: [], prerequisites: [], readiness: { ready: true, unblocks_count: 0 }, timeline: [] });
      }
      if (path === '/api/flywheel/dashboard' && method === 'GET') return json(200, buildFwDashboard(sim));
      if (path === '/api/flywheel/health' && method === 'GET') return json(200, { now_ms: Date.now(), suites: [], findings: [], bindings: [] });
      if (path === '/api/flywheel/triage' && method === 'GET') {
        const st = u.searchParams.get('status') ?? 'all';
        return json(200, {
          items: sim.bindings
            .filter((b) => st === 'all' || b.status === st)
            .map((b) => ({ binding_id: b.binding_id, title: b.title, triage_status: b.status, revision_fingerprint: b.rev })),
        });
      }
      if (path.startsWith('/api/flywheel/triage/') && method === 'POST') {
        const id = decodeURIComponent(path.slice('/api/flywheel/triage/'.length));
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? '');
        const action = String(body['action'] ?? '');
        const expectedRevision = String(body['expected_revision'] ?? '');
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        sim.fwPosts.push({ bindingId: id, action, clientOpId: opId, expectedRevision });
        const step = await applyPreFault(opId, popFault(opId, method, path));
        if (step === 'stop') return;
        const b = sim.bindings.find((x) => x.binding_id === id);
        if (b && expectedRevision !== b.rev) {
          return json(409, { ok: false, code: 'revision_conflict', error: 'revision conflict', current_revision: b.rev });
        }
        if (b) b.status = action === 'defer' ? 'deferred' : action === 'reject' ? 'rejected' : action === 'accept' ? 'accepted' : 'pending';
        const seq = ++sim.seq;
        const outcome = { ok: true, seq, binding_id: id, triage_status: b?.status ?? 'pending' };
        sim.committedOps.set(opId, { seq, outcome });
        sim.order.push(`fw:${id}:${action}`);
        if (step === 'drop-ack') { hangResponse(req, res, opId); return; }
        return json(200, outcome);
      }

      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) {
        res.writeHead(404);
        res.end(`not found: ${path}`);
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-offline-sp1-cdp-'));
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
        const p = pendingCdp.get(msg.id);
        pendingCdp.delete(msg.id);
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
    await send('Network.enable');
  });

  after(async () => {
    closeHung();
    ws?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((res) => chrome!.once('exit', () => res()));
      chrome.kill('SIGKILL');
      await exited;
    }
    server?.close();
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  // Shared in-page bootstrap wiring real createStoreTransport (/api/commit + /api/ops/{id}),
  // real IndexedDB + Web Locks, #pane-topbar, Swarm (feed/reactions/channels), Tasks (board+detail),
  // Feedback dialog controller, and Flywheel view.
  const mountHarnessJs = (opts: {
    instanceId: string;
    user: string;
    storeId?: string;
    attemptTimeoutMs: number;
    retryBaseMs: number;
    startOffline?: boolean;
    randomVal?: number;
  }) => `(async () => {
    const cfg = ${JSON.stringify(opts)};
    const {
      idbMod, stateMod, storeMod, memMod, reactive, clientMod, dispatchMod, doorsMod,
      widgetsMod, themeMod, wb, wbOmnibox, wbFeedback, swarm, swarmBus, swarmCh, swarmMsg,
      swarmOutbox, swarmRx, tasks, fw,
    } = window.__sp1;
    if (window.__h) { window.__h.dispose(); delete window.__h; }
    const app = document.getElementById('app');
    app.replaceChildren();
    document.querySelectorAll('imp-toast, #imp-wb-sync-queue, imp-dialog[data-widget="workbench.feedback"]').forEach((e) => e.remove());

    const topPane = Object.assign(document.createElement('header'), { id: 'pane-topbar' });
    const feedHost = Object.assign(document.createElement('div'), { id: 'sp1-feed', className: 'sp1-pane' });
    const rowStage = Object.assign(document.createElement('div'), { id: 'sp1-rows', className: 'sp1-pane swarm-feed' });
    const chHost = Object.assign(document.createElement('div'), { id: 'sp1-ch', className: 'sp1-pane' });
    const boardHost = Object.assign(document.createElement('div'), { id: 'sp1-board', className: 'sp1-pane' });
    const detailHost = Object.assign(document.createElement('div'), { id: 'sp1-detail', className: 'sp1-pane' });
    const fwHost = Object.assign(document.createElement('div'), { id: 'sp1-fw', className: 'sp1-pane' });
    app.append(topPane, feedHost, rowStage, chHost, boardHost, detailHost, fwHost);

    const ac = new AbortController();
    const storeId = cfg.storeId || 'default';
    const principalHash = wb.computePrincipalHash(cfg.user, true);
    const idb = idbMod.createIdbStorage({ instanceId: cfg.instanceId, principalHash, storeId, indexedDB, signal: ac.signal });
    const cache = wb.createOfflineCache({ idb, isOnline: () => state.sync.peek().phase === 'live' });
    const storage = wb.createWorkbenchIdbStateStorage({
      idb, indexedDB, caches, offlineCache: cache, storeId,
      allowLegacyMigration: false, getActiveViewId: () => 'chat',
    });
    const mem = memMod.createMemoryTransport({ storeId });
    if (cfg.startOffline) mem.setFaults({ offline: true });
    const httpTr = storeMod.createStoreTransport({
      baseUrl: location.origin,
      instanceId: cfg.instanceId,
      useSharedWorker: false,
      attemptTimeoutMs: cfg.attemptTimeoutMs,
      signal: ac.signal,
    });
    const transport = {
      connect: (cur, cb, sig) => mem.connect(cur, cb, sig),
      read: (sid, q, sig) => mem.read(sid, q, sig),
      async commit(req, sig) {
        const res = await httpTr.commit(req, sig);
        if (res.ok) {
          // Mirror committed write into local SSE stream so messages/reactions retire cleanly.
          const mRes = await mem.commit(req, sig);
          if (mRes.ok) return { ...res, headSeq: mRes.headSeq };
        }
        return res;
      },
      probeOp: (sid, id, sig) => httpTr.probeOp(sid, id, sig),
    };
    const state = stateMod.createState({
      storeId,
      instanceId: cfg.instanceId,
      principalHash,
      transport,
      storage,
      locks: idbMod.createLeaderLock({ locks: navigator.locks, storage: localStorage }),
      attemptTimeoutMs: cfg.attemptTimeoutMs,
      retryBaseMs: cfg.retryBaseMs,
      ...(typeof cfg.randomVal === 'number' ? { random: () => cfg.randomVal } : {}),
      url: null,
    });
    const client = clientMod.createImpClient({ baseUrl: location.origin, instanceId: cfg.instanceId });
    const dispatcher = dispatchMod.createDispatcher({
      confirmSeal: doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) }),
    });
    const bus = swarmBus.acquireSwarmBus(document, ac.signal);
    swarmOutbox.bindSwarmOutboxState(bus, state, ac.signal);

    // Blob upload executor
    state.registerActionExecutor('blob.upload', wbOmnibox.createBlobUploadExecutor({
      uploadBlob: async (file, sig) => {
        const r = await fetch('/api/blobs?filename=' + encodeURIComponent(file.name), {
          method: 'POST', headers: { 'content-type': file.type || 'application/octet-stream' }, body: file, signal: sig,
        });
        if (!r.ok) throw Object.assign(new Error('upload ' + r.status), { status: r.status });
        const j = await r.json();
        return { blobId: j.id, name: j.filename, mime: j.mime, size: j.size_bytes };
      },
      getLastSeq: () => state.sync.peek().lastSeq,
    }), ac.signal);

    // Channel API + executors + drawer list
    const chBase = swarmOutbox.createChannelsApiClient({ fetchFn: (u, i) => fetch(u, i) });
    swarmOutbox.registerChannelOutboxExecutors({ state, api: chBase, toNode: swarmCh.channelRecordToNode, signal: ac.signal });
    const chApi = swarmOutbox.wrapChannelsApiWithOutbox(chBase, state, swarmCh.channelRecordToNode);
    const chList = swarmCh.createChannelListController(document, chHost, {
      signal: ac.signal, bus, drawerHost: chHost, onSelect: () => {},
      getPendingLabel: (id) => swarmOutbox.getChannelPendingLabel(state, id),
    });
    const chItems = reactive.signal([
      { id: 'main', label: 'main', description: 'Main', source: 'builtin', order: 0 },
      { id: 'ch-edit', label: 'ch-edit', description: 'server topic v3', source: 'user', order: 1, version: 3 },
    ]);
    reactive.effect(() => {
      void state.outbox.value;
      void state.sync.value;
      chList.update(chItems.value, 'main', true, false, false, true);
    }, { signal: ac.signal });

    // Swarm feed widget
    const registry = widgetsMod.createWidgetRegistry({
      state, theme: reactive.signal(themeMod.resolveTheme()), dispatcher, allowFirstParty: true,
    });
    swarm.registerSwarmWidgets(registry, { state, signal: ac.signal, getViewerUserName: () => cfg.user });
    const mFeed = await registry.mount({
      kind: 'swarm.feed', paneId: 'sp1-feed', root: feedHost, signal: ac.signal, params: { selfId: cfg.user },
    });

    // Tasks executors + board + detail
    const taskReg = { register: () => {} };
    tasks.registerWidgets(taskReg, { client, state, offlineCache: cache, signal: ac.signal, getViewerUserName: () => cfg.user });
    const mkParams = (init) => {
      const s = reactive.signal(init);
      const subs = new Set();
      return {
        get value() { return s.value; },
        set value(v) { s.value = v; for (const fn of [...subs]) fn(v); },
        peek: () => s.peek(),
        subscribe: (fn) => { subs.add(fn); return () => subs.delete(fn); },
      };
    };
    const detailParams = mkParams({ view: 'tasks', task: 't-1' });
    const mkTaskCtx = (paramsSig) => ({
      paneId: 'sp1-t',
      params: paramsSig,
      state: { sync: state.sync, local: state.local.bind(state) },
      theme: reactive.signal(themeMod.resolveTheme()),
      signal: ac.signal,
      dispatch: async () => undefined,
    });
    const board = tasks.mountTasksBoard(boardHost, mkTaskCtx(mkParams({ view: 'tasks', tab: 'pipeline' })), {
      client, state, offlineCache: cache, getViewerUserName: () => cfg.user,
    });
    const detail = tasks.mountTasksDetail(detailHost, mkTaskCtx(detailParams), {
      client, state, offlineCache: cache, getViewerUserName: () => cfg.user,
    });

    // Feedback controller (real dialog, text-only default)
    const fb = wbFeedback.createWorkbenchFeedback({
      doc: document,
      annotatorCssUrl: '/components/canvas_annotator.css',
      getUiVersion: () => 'sp1',
      enabled: reactive.signal(true),
      defaultIncludeScreenshot: reactive.signal(false),
      getSnapshotMeta: () => ({
        url: location.href, view: 'chat', threadId: '', focusedPane: 'sp1-feed',
        viewportMode: innerWidth < 768 ? 'mobile' : 'desktop',
        syncPhase: state.sync.peek().phase, lastSeq: state.sync.peek().lastSeq,
        pendingCount: state.sync.peek().pendingCount,
      }),
      getRecentErrors: () => [],
      submit: async (req, sig) => {
        const r = await fetch('/api/feedback', {
          method: 'POST',
          headers: { 'content-type': 'application/json', 'idempotency-key': req.clientOpId },
          body: JSON.stringify({ title: req.title, body: req.body, images: req.images, client_op_id: req.clientOpId }),
          signal: sig,
        });
        const j = await r.json().catch(() => ({}));
        if (r.ok) return { ok: true, id: j.id || 'fb', seq: j.seq };
        return { ok: false, retryable: r.status === 408 || r.status === 429 || r.status >= 500, status: r.status, message: j.error || String(r.status) };
      },
      state,
      offlineCache: cache,
      openSettings: () => {},
      signal: ac.signal,
    });

    // Flywheel widget
    let fwFactory = null;
    let fwCtrl = null;
    fw.registerWidgets(
      { register: (_m, o) => { fwFactory = o.factory; } },
      { client, state, storage: idb, signal: ac.signal, navigate: () => {}, onController: (c) => { fwCtrl = c; } },
    );
    const fwParams = { view: 'flywheel' };
    fwFactory(fwHost, {
      params: { peek: () => fwParams, subscribe: () => () => {} },
      state,
      subscribeScopedDelta: () => () => {},
      signal: ac.signal,
    });

    // Topbar with Sync & Queue + Feedback queuedCount pip
    wb.mountWorkbenchTopbar(topPane, {
      view: reactive.signal('chat'),
      slots: reactive.signal([]),
      viewActions: reactive.signal([]),
      navigateView: () => {},
      dispatcher,
      signal: ac.signal,
      sync: { state },
      feedback: { enabled: reactive.signal(true), open: fb.open, queuedCount: fb.queuedCount },
    });

    await state.ready;
    state.setActionsSettled(true);
    const wantPhase = cfg.startOffline ? 'offline' : 'live';
    for (let i = 0; i < 100 && state.sync.peek().phase !== wantPhase; i++) {
      await new Promise((r) => setTimeout(r, 10));
    }

    // Track CLS (excluding recent user input)
    let cls = 0;
    const po = new PerformanceObserver((list) => {
      for (const e of list.getEntries()) if (!e.hadRecentInput) cls += e.value;
    });
    po.observe({ type: 'layout-shift', buffered: false });

    const chipInfo = () => {
      const c = topPane.querySelector('[data-part="sync-chip"]');
      if (!c) return null;
      return {
        kind: c.dataset.kind,
        tone: c.dataset.tone,
        spinning: c.dataset.spinning,
        full: c.querySelector('.imp-wb-sync-label-full')?.textContent ?? '',
        compact: c.querySelector('.imp-wb-sync-label-compact')?.textContent ?? '',
        title: c.title,
        aria: c.getAttribute('aria-label') ?? '',
        expanded: c.getAttribute('aria-expanded') ?? '',
      };
    };

    window.__h = {
      state, mem, httpTr, idb, cache, client, dispatcher, bus, ac,
      chApi, chList, chItems, board, detail, detailParams, fb,
      get fwCtrl() { return fwCtrl; },
      topPane, feedHost, rowStage, chHost, boardHost, detailHost, fwHost,
      chipInfo,
      resetCls: () => { cls = 0; },
      getCls: () => cls,
      dispose: () => {
        po.disconnect();
        mFeed.unmount();
        board.dispose();
        detail.dispose();
        ac.abort();
        httpTr.close();
        state.dispose();
      },
    };
    return { phase: state.sync.peek().phase, outboxCount: state.outbox.peek().length };
  })()`;

  it('1. frame-0 Pending (0 ms) on healthy & 2s-delayed live writes across all 6 surfaces at 1440x900 & 443x862 (0 stall, 0 dupes, CLS <= 0.01)', async () => {
    for (const [width, height, mobile] of [[1440, 900, false], [443, 862, true]] as const) {
      resetSim();
      errors.length = 0;
      await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      await navigateFresh();

      const boot = await evalJs<{ phase: string }>(mountHarnessJs({
        instanceId: `inst_sp1_vp_${width}`,
        user: 'alice',
        attemptTimeoutMs: 5_000,
        retryBaseMs: 60,
        randomVal: 0.5,
      }));
      assert.equal(boot.phase, 'live');

      // Wait for initial Tasks board/detail & Flywheel triage row to hydrate.
      await waitUntil(() => evalJs<boolean>(`Boolean(
        document.querySelector('#sp1-board [data-task-id="t-1"]')
        && document.querySelector('#sp1-detail')?.textContent?.includes('Alpha task')
        && document.querySelector('#sp1-fw imp-flywheel-view[data-load-state="content"]')
      )`), `initial hydration at ${width}x${height}`);

      // (a) Healthy fast-ack Chat + compact row + quiet read marker + 0px overflow.
      const healthy = await evalJs<Record<string, unknown>>(`(async () => {
        const h = window.__h;
        const { swarmBus, swarmMsg, swarmOutbox } = window.__sp1;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        // Passive quiet read marker MUST NOT flash Pending or show sync chip.
        const rmP = swarmOutbox.enqueueReadMarker(h.state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 2 });
        const quietChip = h.chipInfo();
        const quietVis = h.state.sync.peek().visiblePendingCount;
        await rmP;
        for (let i = 0; i < 100 && h.state.outbox.peek().length > 0; i++) await new Promise((r) => setTimeout(r, 10));

        // Healthy chat send: measure frame-0 (synchronous, before await) Pending chip + badge.
        const t0 = performance.now();
        const sendP = swarmBus.enqueueSwarmMessage(h.state, h.bus, {
          text: 'Healthy hello', clientOpId: 'm-ok-1', author: 'human:alice',
        });
        const f0Chip = h.chipInfo();
        const f0Vis = h.state.sync.peek().visiblePendingCount;
        const f0Art = h.feedHost.querySelector('article[data-message-id="msg-m-ok-1"]');
        const f0Badge = f0Art?.querySelector('[data-part="pending-badge"]');
        const f0BadgeText = f0Badge?.textContent?.trim() ?? '';
        const f0BadgeHidden = f0Badge ? f0Badge.hidden : null;
        const f0CommitState = f0Art?.dataset.commitState ?? '';
        const f0HasExtraBar = Boolean(f0Art?.querySelector('[data-part="outbox-bar"]'));
        const f0TopOver = h.topPane.scrollWidth - h.topPane.clientWidth;
        const f0DocOver = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const f0RowH = f0Art ? f0Art.getBoundingClientRect().height : 0;
        const entry = await sendP;
        const enqueueMs = performance.now() - t0;

        // Wait for fast ack & SSE retirement.
        for (let i = 0; i < 150; i++) {
          const a = h.feedHost.querySelector('article[data-message-id="msg-m-ok-1"]');
          if (!h.chipInfo() && a && !a.dataset.commitState && a.querySelector('[data-part="pending-badge"]')?.hidden !== false) break;
          await new Promise((r) => setTimeout(r, 10));
        }
        const ackArts = h.feedHost.querySelectorAll('article[data-message-id="msg-m-ok-1"]');
        const ackRowH = ackArts[0]?.getBoundingClientRect().height ?? 0;

        // Compact row height with Pending badge vs settled.
        const now = Date.now();
        const mkMsg = (over) => ({
          id: 'c-1', seq: 1, createdAt: now, updatedAt: now, version: 1,
          author: 'human:alice', authorKind: 'human', body: 'Short line',
          status: 'sent', pending: false, tainted: false,
          tags: ['message'], mentions: [], about: [], cites: [], attachments: [],
          replyCount: 0, replyAuthors: [], lastReplyAt: null, rootId: null, ...over,
        });
        const hooks = {
          signal: h.ac.signal,
          outboxState: h.state,
          getKnowledge: () => new Map(),
          onOpenThread: () => {},
          onOpenProfile: () => {},
          onRetry: () => {},
          onRestoreDraft: () => {},
          onZoomImage: () => {},
          onToggleAudit: () => {},
          getProfileContext: () => ({ selfId: 'alice' }),
        };
        const cRow = swarmMsg.renderStreamRow(document, { kind: 'message', key: 'c-1', message: mkMsg({ pending: true, pendingStatus: 'queued', status: 'sending', clientOpId: 'c-op-1' }), compact: true }, hooks);
        h.rowStage.appendChild(cRow);
        const cBadge = cRow.querySelector('[data-part="pending-badge"]');
        const cBadgeInfo = { text: cBadge?.textContent, state: cBadge?.dataset.commitState, h: cBadge?.getBoundingClientRect().height ?? 0, border: cBadge ? getComputedStyle(cBadge).borderTopStyle : '' };
        const cPendH = cRow.getBoundingClientRect().height;
        swarmMsg.renderStreamRow(document, { kind: 'message', key: 'c-1', message: mkMsg({}), compact: true }, hooks, { prev: cRow });
        const cAckH = cRow.getBoundingClientRect().height;
        const cAckBadge = cRow.querySelector('[data-part="pending-badge"]');

        return {
          quietChip, quietVis, f0Chip, f0Vis, f0BadgeText, f0BadgeHidden, f0CommitState, f0HasExtraBar,
          f0TopOver, f0DocOver, f0RowH, ackRowH, entryStatus: entry.status, enqueueMs,
          ackCount: ackArts.length, ackChip: h.chipInfo(),
          cBadgeInfo, cPendH, cAckH, cAckBadgeGone: cAckBadge === null,
        };
      })()`);

      assert.equal(healthy['quietChip'], null, `quiet read marker must not show sync chip at ${width}`);
      assert.equal(healthy['quietVis'], 0);
      assert.equal((healthy['f0Chip'] as { full: string; spinning: string })?.full, '1 pending', `frame-0 topbar at ${width}`);
      assert.equal((healthy['f0Chip'] as { spinning: string })?.spinning, 'true');
      assert.equal(healthy['f0Vis'], 1);
      assert.equal(healthy['f0CommitState'], 'pending', `frame-0 chat commitState at ${width}`);
      assert.equal(healthy['f0BadgeText'], 'Pending', `frame-0 chat badge text at ${width}`);
      assert.equal(healthy['f0BadgeHidden'], false);
      assert.equal(healthy['f0HasExtraBar'], false, 'live Pending chat uses inline badge with no extra strip');
      assert.ok((healthy['f0TopOver'] as number) <= 0, `topbar overflow ${healthy['f0TopOver']} at ${width}`);
      assert.ok((healthy['f0DocOver'] as number) <= 0, `doc overflow ${healthy['f0DocOver']} at ${width}`);
      assert.equal(healthy['entryStatus'], 'queued');
      assert.ok((healthy['enqueueMs'] as number) < 500, `enqueue stalled: ${healthy['enqueueMs']}ms`);
      assert.equal(healthy['ackCount'], 1, 'zero duplicate chat rows after ack');
      assert.equal(healthy['ackChip'], null, 'topbar clears cleanly after ack');
      assert.ok(Math.abs((healthy['f0RowH'] as number) - (healthy['ackRowH'] as number)) <= 1, `chat row height shifted: ${healthy['f0RowH']} -> ${healthy['ackRowH']}`);
      const cbi = healthy['cBadgeInfo'] as { text: string; state: string; h: number; border: string };
      assert.equal(cbi.text, 'Pending');
      assert.equal(cbi.state, 'pending');
      assert.equal(cbi.border, 'dashed');
      assert.ok(cbi.h <= 24, `badge height ${cbi.h}px <= 24px`);
      assert.equal(healthy['cAckBadgeGone'], true);

      // (b) Real 2s-delayed live commit (plus queued Reaction, Channel, Task create/update/defer/decide/proposal,
      //     Feedback real dialog, and Flywheel triage all committing at 0 ms with 0 UI stall!).
      sim.opFaults.set('m-slow-2s', [{ kind: 'delay', ms: 2_000 }]);
      const delayed = await evalJs<Record<string, unknown>>(`(async () => {
        const h = window.__h;
        const { swarmBus, swarmRx, swarmOutbox, tasks, tasksDetail } = window.__sp1;
        const baseTaskH = h.boardHost.querySelector('[data-task-id="t-1"]').getBoundingClientRect().height;
        const baseFwH = h.fwHost.getBoundingClientRect().height;
        const rx = swarmRx.createSwarmReactionsController({
          host: h.rowStage, state: h.state, hubKey: h.bus, getSelfId: () => 'alice', signal: h.ac.signal,
        });
        const cRow = h.rowStage.querySelector('article');
        rx.attachRow(cRow, { id: 'c-1', createdAt: Date.now(), compact: true, canReact: true });

        // Open channel drawer so we can inspect rendered channel row badge + height.
        h.chItems.value = [...h.chItems.peek(), { id: 'ops', label: 'ops', description: 'v1', source: 'user', order: 2, version: 1 }];
        h.chList.open();
        await new Promise((r) => requestAnimationFrame(r));

        // Open real Feedback dialog before timing submit.
        await h.fb.openDialog();
        const fbDlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
        fbDlg.querySelector('[data-destination="impromptu"]')?.click();
        const sumHost = fbDlg.querySelector('imp-input[aria-label="Summary"]');
        const sumInp = sumHost.querySelector('input');
        sumHost.value = 'Spotty feedback ${width}';
        sumInp.value = 'Spotty feedback ${width}';
        sumInp.dispatchEvent(new Event('input', { bubbles: true }));

        const t0 = performance.now();
        // 1. 2s-delayed Chat message
        const pMsg = swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Slow 2s msg', clientOpId: 'm-slow-2s', author: 'human:alice' });
        const msgF0Chip = h.chipInfo()?.full;
        // 2. Reaction toggle (frame-0)
        const pRx = rx.toggle('c-1', '👍');
        const rxBtn = cRow.querySelector('.swarm-rx-chip[data-reaction-key="👍"]');
        const rxF0 = {
          pending: rxBtn?.hasAttribute('data-pending') ?? false,
          state: rxBtn?.dataset.commitState ?? '',
          aria: rxBtn?.getAttribute('aria-label') ?? '',
          border: rxBtn ? getComputedStyle(rxBtn).borderTopStyle : '',
        };
        // 3. Channel create (frame-0)
        const pCh = h.chApi.createChannel({ name: 'ops', description: 'v1', client_op_id: 'ch-ops-1' });
        const chBadge = h.chHost.querySelector('[data-channel-id="ops"] [data-part="channel-pending"], [data-pending-label] [data-part="channel-pending"]');
        const chRow = chBadge?.closest('[data-pending-label]');
        const chF0 = {
          text: chBadge?.textContent?.trim() ?? '',
          state: chBadge?.dataset.commitState ?? '',
          rowH: chRow ? chRow.getBoundingClientRect().height : 0,
        };
        // 4. Task update on t-1 (frame-0) + create + decide + proposal defer + proposal 403
        const pTu = tasks.submitTaskUpdate({ client: h.client, outbox: h.state, taskId: 't-1', input: { expected_version: 1, title: 'Alpha edited', client_op_id: 'tu-1' } });
        const t1Card = h.boardHost.querySelector('[data-task-id="t-1"]');
        const t1Badge = t1Card?.querySelector('[data-part="outbox-badge"]');
        const detBadge = h.detailHost.querySelector('[data-part="outbox-badge"]');
        const taskF0 = {
          boardText: t1Badge?.textContent?.trim() ?? '',
          boardState: t1Badge?.dataset.commitState ?? '',
          boardTitle: t1Card?.textContent?.includes('Alpha edited') ?? false,
          boardH: t1Card ? t1Card.getBoundingClientRect().height : 0,
          detailText: detBadge?.textContent?.trim() ?? '',
          detailState: detBadge?.dataset.commitState ?? '',
        };
        const pTc = tasks.submitTaskCreate({ client: h.client, outbox: h.state, input: { id: 't-new-1', title: 'Fresh spotty', status: 'in_progress', client_op_id: 'tc-1' } });
        const pDec = tasks.submitTaskDecide({ client: h.client, outbox: h.state, taskId: 't-dec', input: { action: 'resolve', decision_id: 'd-1', answer: 'Yes', expected_version: 1, client_op_id: 'td-1' } });
        const pProp = tasksDetail.resolveTaskProposal(h.client, 'prop-1', 'defer', 'default', undefined, h.ac.signal, { expectedVersion: 1, outbox: h.state, deferredUntilMs: Date.now() + 600_000 });
        const pPropFail = tasksDetail.resolveTaskProposal(h.client, 'prop-fail', 'accept', 'default', undefined, h.ac.signal, { expectedVersion: 1, outbox: h.state });
        // 5. Flywheel triage defer (frame-0)
        const pFw = h.fwCtrl.triage({ bindingId: 'bind-1', action: 'defer', expectedRevision: 'rv-1' });
        const fwChip = h.fwHost.querySelector('.fw-queued-chip[data-binding-id="bind-1"]');
        const fwRow = fwChip?.closest('.fw-outbox-queued-row');
        const fwF0 = {
          text: fwChip?.querySelector('.fw-queued-chip-label')?.textContent?.trim() ?? '',
          state: fwChip?.dataset.commitState ?? '',
          rowState: fwRow?.dataset.commitState ?? '',
          rowH: fwRow ? fwRow.getBoundingClientRect().height : 0,
        };
        // 6. Feedback real dialog submit (frame-0 text-only enqueue)
        const fbSend = fbDlg.querySelector('[data-action="submit"]');
        (fbSend.querySelector('button') || fbSend).click();
        const fbF0 = {
          queuedCount: h.fb.queuedCount.peek(),
          btnAria: h.topPane.querySelector('#imp-wb-feedback-btn')?.getAttribute('aria-label') ?? '',
        };
        const allF0Chip = h.chipInfo();
        const syncTopOver = h.topPane.scrollWidth - h.topPane.clientWidth;

        await Promise.all([pMsg, pRx, pCh, pTu, pTc, pDec, pProp, pPropFail, pFw]);
        const allReturnedMs = performance.now() - t0;

        // Switch tasks.detail to the still-pending created task t-new-1 and track any blank flash on ack.
        h.detailParams.value = { view: 'tasks', task: 't-new-1' };
        await new Promise((r) => setTimeout(r, 20));
        const newDetPending = {
          hasTitle: h.detailHost.textContent?.includes('Fresh spotty') ?? false,
          badge: h.detailHost.querySelector('[data-part="outbox-badge"]')?.textContent?.trim() ?? '',
          hasErr: Boolean(h.detailHost.querySelector('.imp-tasks-error, .imp-tasks-inline-error')),
        };
        let detailBlanked = false;
        const mo = new MutationObserver(() => {
          if (!(h.detailHost.textContent || '').includes('Fresh spotty')) detailBlanked = true;
        });
        mo.observe(h.detailHost, { childList: true, subtree: true });

        // Close channel drawer, open Sync & Queue popover symmetrically, verify Pending badges.
        h.chList.close('programmatic', false);
        const syncBtn = h.topPane.querySelector('[data-part="sync-chip"]');
        syncBtn.click();
        await new Promise((r) => setTimeout(r, 20));
        const pop = document.getElementById('imp-wb-sync-queue');
        const popBadges = [...(pop?.querySelectorAll('[data-part="sync-item-badge"]') ?? [])].map((b) => b.dataset.commitState + ':' + b.textContent);
        const popExpanded = syncBtn.getAttribute('aria-expanded');
        syncBtn.click();
        await new Promise((r) => setTimeout(r, 20));
        const popClosedExpanded = syncBtn.getAttribute('aria-expanded');

        // Still Pending at ~500 ms while 2s commit is in flight.
        await new Promise((r) => setTimeout(r, 500));
        const midChip = h.chipInfo()?.full;
        const midElapsed = performance.now() - t0;

        // Measure CLS across the settle of the 2s-delayed message (before other rows finish/remove).
        h.resetCls();
        for (let i = 0; i < 200; i++) {
          const left = h.state.outbox.peek().filter((e) => e.status === 'queued' || e.status === 'inflight');
          if (left.length === 0) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => setTimeout(r, 120));
        mo.disconnect();
        const totalMs = performance.now() - t0;
        const settleCls = h.getCls();

        // Tasks Pipeline no longer renders inline proposal cards; verify the failed
        // proposal stays unhidden in the outbox overlay and surfaces Needs review in Sync & Queue.
        const reviewChip = h.chipInfo();
        const pfOp = h.state.outbox.peek().find((e) => e.status === 'failed');
        const propOverlay = tasks.applyTasksOutboxOverlay(
          [],
          [{ id: 'prop-fail', title: 'Locked proposal', area: null, rule: 'cluster', member_ids: [], members: [], node_version: 1, updated_at: 0 }],
          h.state.outbox.peek(),
        );
        const propFailOverlay = {
          kept: propOverlay.proposals.some((p) => p.id === 'prop-fail'),
          status: propOverlay.pendingById.get('prop-fail') ?? null,
          opKind: pfOp?.action?.kind ?? null,
          opId: pfOp?.action?.payload?.id ?? null,
        };
        syncBtn.click();
        await new Promise((r) => setTimeout(r, 20));
        const reviewPop = document.getElementById('imp-wb-sync-queue');
        const propFailBadgeEl = reviewPop?.querySelector('[data-part="sync-item-badge"]');
        const propFailBadge = propFailBadgeEl
          ? { text: propFailBadgeEl.textContent?.trim(), state: propFailBadgeEl.dataset.commitState }
          : null;
        syncBtn.click();
        await new Promise((r) => setTimeout(r, 20));
        const rxAfter = cRow.querySelector('.swarm-rx-chip[data-reaction-key="👍"]');
        const newDetAfter = {
          hasTitle: h.detailHost.textContent?.includes('Fresh spotty') ?? false,
          badge: h.detailHost.querySelector('[data-part="outbox-badge"]')?.textContent?.trim() ?? '',
        };
        const t1AfterBadge = h.boardHost.querySelector('[data-task-id="t-1"] [data-part="outbox-badge"]')?.textContent ?? '';
        const chAfterLabel = swarmOutbox.getChannelPendingLabel(h.state, 'ops');
        const slowArts = h.feedHost.querySelectorAll('article[data-message-id="msg-m-slow-2s"]').length;
        // Dismiss failed proposal so chip clears cleanly.
        if (pfOp) h.state.dismissOp(pfOp.clientOpId);
        await new Promise((r) => setTimeout(r, 20));
        return {
          baseTaskH, baseFwH, msgF0Chip, rxF0, chF0, taskF0, fwF0, fbF0,
          allF0Chip, syncTopOver, allReturnedMs, newDetPending, detailBlanked,
          popBadges, popExpanded, popClosedExpanded, midChip, midElapsed, totalMs, settleCls,
          propFailBadge, propFailOverlay,
          rxAfterPending: rxAfter?.hasAttribute('data-pending') ?? null,
          rxAfterState: rxAfter?.dataset.commitState ?? '',
          newDetAfter, t1AfterBadge, chAfterLabel, reviewChip, slowArts,
          finalChip: h.chipInfo(),
        };
      })()`);

      assert.equal(delayed['msgF0Chip'], '1 pending');
      const rxF0 = delayed['rxF0'] as { pending: boolean; state: string; aria: string; border: string };
      assert.equal(rxF0.pending, true, `frame-0 reaction pending at ${width}`);
      assert.equal(rxF0.state, 'pending');
      assert.match(rxF0.aria, /\(Pending\)$/);
      assert.equal(rxF0.border, 'dashed');
      const chF0 = delayed['chF0'] as { text: string; state: string; rowH: number };
      assert.equal(chF0.text, 'Pending', `frame-0 channel badge at ${width}`);
      assert.equal(chF0.state, 'pending');
      assert.ok(chF0.rowH > 0 && chF0.rowH <= (mobile ? 56 : 40), `channel row height ${chF0.rowH}px at ${width}`);
      const taskF0 = delayed['taskF0'] as { boardText: string; boardState: string; boardTitle: boolean; boardH: number; detailText: string; detailState: string };
      assert.equal(taskF0.boardText, 'Pending', `frame-0 task board badge at ${width}`);
      assert.equal(taskF0.boardState, 'pending');
      assert.equal(taskF0.boardTitle, true);
      assert.equal(taskF0.detailText, 'Pending', `frame-0 task detail badge at ${width}`);
      assert.equal(taskF0.detailState, 'pending');
      assert.ok(Math.abs(taskF0.boardH - (delayed['baseTaskH'] as number)) <= 1, `task card height shifted ${delayed['baseTaskH']} -> ${taskF0.boardH} at ${width}`);
      const fwF0 = delayed['fwF0'] as { text: string; state: string; rowState: string; rowH: number };
      assert.match(fwF0.text, /Pending/, `frame-0 flywheel chip at ${width}: ${fwF0.text}`);
      assert.equal(fwF0.state, 'pending');
      assert.ok(fwF0.rowH <= (delayed['baseFwH'] as number) + 1, `flywheel row grew ${delayed['baseFwH']} -> ${fwF0.rowH} at ${width}`);
      const fbF0 = delayed['fbF0'] as { queuedCount: number; btnAria: string };
      assert.equal(fbF0.queuedCount, 1, `frame-0 feedback queuedCount at ${width}`);
      assert.match(fbF0.btnAria, /1 queued/);
      assert.equal((delayed['allF0Chip'] as { full: string })?.full, '10 pending', `all 10 writes visible at frame 0 at ${width}`);
      assert.ok((delayed['syncTopOver'] as number) <= 0, `topbar overflow ${delayed['syncTopOver']} at ${width}`);
      assert.ok((delayed['allReturnedMs'] as number) < 800, `writes stalled on 2s delay: ${delayed['allReturnedMs']}ms`);
      assert.deepEqual(delayed['newDetPending'], { hasTitle: true, badge: 'Pending', hasErr: false });
      assert.equal(delayed['detailBlanked'], false, 'pending task.create detail must not blank on ack');
      assert.equal(delayed['popExpanded'], 'true');
      assert.equal(delayed['popClosedExpanded'], 'false');
      const popBadges = delayed['popBadges'] as string[];
      assert.equal(popBadges.length, 10);
      assert.ok(popBadges.every((b) => b === 'pending:Pending'), `unexpected popover badges: ${popBadges.join(',')}`);
      assert.equal(delayed['midChip'], '10 pending');
      assert.ok((delayed['totalMs'] as number) >= 1_950, `expected real 2s delay, got ${delayed['totalMs']}ms`);
      assert.deepEqual(delayed['propFailBadge'], { text: 'Needs review', state: 'review' });
      assert.deepEqual(delayed['propFailOverlay'], {
        kept: true,
        status: 'failed',
        opKind: 'task.proposal_resolve',
        opId: 'prop-fail',
      });
      assert.equal(delayed['rxAfterPending'], false);
      assert.equal(delayed['rxAfterState'], '');
      assert.deepEqual(delayed['newDetAfter'], { hasTitle: true, badge: '' });
      assert.equal(delayed['t1AfterBadge'], '');
      assert.equal(delayed['chAfterLabel'], '');
      assert.equal((delayed['reviewChip'] as { full: string })?.full, '1 need review');
      assert.equal(delayed['slowArts'], 1, 'zero duplicate rows after 2s settle');
      assert.equal(delayed['finalChip'], null);
      assert.equal(sim.feedbacks.length, 1);
      assert.equal(sim.attempts.get('m-slow-2s'), 1);
      assert.equal(sim.proposals.some((p) => p['id'] === 'prop-1'), false, 'proposal defer committed');
      assert.equal(sim.tasks.get('t-dec')?.status, 'in_progress', 'task decide committed');

      // Measure isolated in-place Pending -> ack CLS on an existing task row (no row addition/removal).
      sim.opFaults.set('tu-cls', [{ kind: 'delay', ms: 120 }]);
      const clsCheck = await evalJs<{ cls: number; pendH: number; ackH: number }>(`(async () => {
        const h = window.__h;
        const { tasks } = window.__sp1;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        h.resetCls();
        const p = tasks.submitTaskUpdate({ client: h.client, outbox: h.state, taskId: 't-1', input: { expected_version: 2, title: 'Alpha stable', client_op_id: 'tu-cls' } });
        const pendH = h.boardHost.querySelector('[data-task-id="t-1"]').getBoundingClientRect().height;
        await p;
        for (let i = 0; i < 100 && h.chipInfo(); i++) await new Promise((r) => setTimeout(r, 20));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const ackH = h.boardHost.querySelector('[data-task-id="t-1"]').getBoundingClientRect().height;
        return { cls: h.getCls(), pendH, ackH };
      })()`);
      assert.ok(clsCheck.cls <= 0.01, `in-place Pending->ack CLS ${clsCheck.cls} > 0.01 at ${width}`);
      assert.ok(Math.abs(clsCheck.pendH - clsCheck.ackH) <= 1, `CLS task height ${clsCheck.pendH} -> ${clsCheck.ackH}`);
      console.log(`SP1_CDP_RECEIPT_${width}x${height} ${JSON.stringify({
        enqueueMs: Number((healthy['enqueueMs'] as number).toFixed(1)),
        allReturnedMs: Number((delayed['allReturnedMs'] as number).toFixed(1)),
        totalMs: Number((delayed['totalMs'] as number).toFixed(0)),
        chatRowH: [healthy['f0RowH'], healthy['ackRowH']],
        compactRowH: [healthy['cPendH'], healthy['cAckH']],
        badgeH: cbi.h,
        chRowH: chF0.rowH,
        taskRowH: [delayed['baseTaskH'], taskF0.boardH, clsCheck.ackH],
        fwRowH: [delayed['baseFwH'], fwF0.rowH],
        cls: Number(clsCheck.cls.toFixed(5)),
        topOver: delayed['syncTopOver'],
        docOver: healthy['f0DocOver'],
      })}`);

      await evalJs('window.__h.dispose(); delete window.__h;');
      assert.deepEqual(errors, [], `unexpected errors at ${width}x${height}: ${errors.join('; ')}`);
    }
  });

  it('2. black-holed, dropped-ack-after-commit, 503, staged blob chain, CAS/unknown Needs review, and Flywheel Undo', async () => {
    resetSim();
    errors.length = 0;
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await navigateFresh();

    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp1_faults',
      user: 'alice',
      attemptTimeoutMs: 300,
      retryBaseMs: 600,
      randomVal: 0.9,
    }));
    await waitUntil(() => evalJs<boolean>(`Boolean(
      document.querySelector('#sp1-board [data-task-id="t-cas-keep"]')
      && document.querySelector('#sp1-fw imp-flywheel-view[data-load-state="content"]')
    )`), 'faults harness hydrated');

    // (a) Dropped-ack-after-commit (server commits then black-holes response) + causal thread reply.
    sim.opFaults.set('m-drop', [{ kind: 'drop-ack' }]);
    const dropRes = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { swarmBus } = window.__sp1;
      const p1 = swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Parent drop-ack', clientOpId: 'm-drop', author: 'human:alice' });
      const f0 = h.chipInfo();
      await p1;
      await swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Child reply', replyTo: 'msg-m-drop', clientOpId: 'm-child', author: 'human:alice' });
      // Wait for 250ms stall timeout -> both parent and dependent child show Queued (non-spinning).
      for (let i = 0; i < 100; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === 'm-drop');
        if (e && e.status === 'queued' && e.attempts === 1 && e.needsProbe) break;
        await new Promise((r) => setTimeout(r, 15));
      }
      const parkedChip = h.chipInfo();
      const parentArt = h.feedHost.querySelector('article[data-message-id="msg-m-drop"]');
      const parentState = parentArt?.dataset.commitState ?? '';
      const parentBadge = parentArt?.querySelector('[data-part="outbox-badge"]')?.textContent?.trim() ?? '';
      const online = navigator.onLine;
      // Trigger retry -> probeOp sees committed -> settles with 0 duplicate POSTs, then child drains.
      h.state.retryNow();
      for (let i = 0; i < 100 && h.chipInfo(); i++) await new Promise((r) => setTimeout(r, 20));
      return { f0, parkedChip, parentState, parentBadge, online, afterChip: h.chipInfo() };
    })()`);
    assert.equal(dropRes['online'], true);
    assert.equal((dropRes['f0'] as { full: string })?.full, '1 pending');
    assert.equal((dropRes['parkedChip'] as { full: string; spinning: string; tone: string })?.full, '2 queued');
    assert.equal((dropRes['parkedChip'] as { spinning: string })?.spinning, 'false');
    assert.equal((dropRes['parkedChip'] as { tone: string })?.tone, 'neutral');
    assert.equal(dropRes['parentState'], 'queued');
    assert.equal(dropRes['parentBadge'], 'Queued');
    assert.equal(dropRes['afterChip'], null);
    assert.equal(sim.attempts.get('m-drop'), 1, 'zero duplicate commit on dropped ack');
    assert.ok(sim.probes.includes('m-drop'), 'probed /api/ops/m-drop before retry');
    assert.ok(sim.abortedOps.includes('m-drop'), 'black-holed HTTP socket aborted on timeout');
    assert.ok(sim.order.indexOf('commit:m-drop') < sim.order.indexOf('commit:m-child'), 'child strictly after parent');

    // (b) Pure black-holed Feedback (never committed) -> timeout -> Queued -> probe not_found -> retry commits once.
    sim.pathFaults.set('POST /api/feedback', [{ kind: 'blackhole' }]);
    const fbBh = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { wbFeedback } = window.__sp1;
      const p = wbFeedback.enqueueFeedbackSubmit({
        state: h.state, cache: h.cache,
        req: { clientOpId: 'fb-bh', title: 'Blackhole note', body: 'x', images: [], context: null },
      });
      const f0 = h.chipInfo()?.full;
      await p;
      for (let i = 0; i < 100; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === 'fb-bh');
        if (e && e.status === 'queued' && e.attempts === 1 && e.needsProbe) break;
        await new Promise((r) => setTimeout(r, 15));
      }
      const parked = h.chipInfo()?.full;
      const toastText = [...document.querySelectorAll('imp-toast')].map((t) => t.textContent || '').join(' | ');
      h.state.retryNow();
      for (let i = 0; i < 100 && h.chipInfo(); i++) await new Promise((r) => setTimeout(r, 20));
      return { f0, parked, toastText, after: h.chipInfo() };
    })()`);
    assert.equal(fbBh['f0'], '1 pending');
    assert.equal(fbBh['parked'], '1 queued');
    assert.match(String(fbBh['toastText']), /Feedback queued/);
    assert.equal(fbBh['after'], null);
    assert.equal(sim.attempts.get('fb-bh'), 2);
    assert.equal(sim.feedbacks.filter((f) => f.clientOpId === 'fb-bh').length, 1);
    assert.ok(sim.probes.includes('fb-bh'));

    // (c) 503 on task update (parks Queued on board card + topbar, probes, recovers) + staged blob -> message chain.
    sim.opFaults.set('tu-503', [{ kind: '503' }]);
    const r503 = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { tasks, wbOmnibox, swarmBus } = window.__sp1;
      const p = tasks.submitTaskUpdate({ client: h.client, outbox: h.state, taskId: 't-1', input: { expected_version: 1, title: 'After 503', client_op_id: 'tu-503' } });
      const f0Badge = h.boardHost.querySelector('[data-task-id="t-1"] [data-part="outbox-badge"]')?.textContent?.trim();
      await p;
      for (let i = 0; i < 100; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === 'tu-503');
        if (e && e.status === 'queued' && e.attempts === 1 && e.needsProbe) break;
        await new Promise((r) => setTimeout(r, 15));
      }
      const qBadge = h.boardHost.querySelector('[data-task-id="t-1"] [data-part="outbox-badge"]');
      const parked = { text: qBadge?.textContent?.trim(), state: qBadge?.dataset.commitState, chip: h.chipInfo()?.full };
      h.state.retryNow();
      for (let i = 0; i < 100 && h.chipInfo(); i++) await new Promise((r) => setTimeout(r, 20));

      // Staged blob.upload -> dependent message
      const att = await wbOmnibox.stageDraftAttachment({
        state: h.state, cache: h.cache, draftKey: 'omni',
        file: new File([new Uint8Array([1, 2, 3, 4])], 'a.bin', { type: 'application/octet-stream' }),
      });
      await swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'With blob', clientOpId: 'm-blob', author: 'human:alice', attachments: [att] });
      for (let i = 0; i < 100 && h.state.outbox.peek().some((e) => e.status !== 'acked'); i++) await new Promise((r) => setTimeout(r, 20));
      return { f0Badge, parked, blobId: att.blobId };
    })()`);
    assert.equal(r503['f0Badge'], 'Pending');
    assert.deepEqual(r503['parked'], { text: 'Queued', state: 'queued', chip: '1 queued' });
    assert.ok(sim.probes.includes('tu-503'));
    assert.equal(sim.tasks.get('t-1')?.title, 'After 503');
    assert.ok(sim.order.indexOf(`blob:${String(r503['blobId'])}`) < sim.order.indexOf('commit:m-blob'));

    // (d) CAS 409 (Keep mine, Take server, Edit & retry) + black-hole -> probe unknown (Check status).
    sim.opFaults.set('m-unk', [{ kind: 'blackhole' }]);
    sim.probeOverrides.set('m-unk', 'unknown');
    const cas = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { tasks, swarmBus } = window.__sp1;
      await tasks.submitTaskUpdate({ client: h.client, outbox: h.state, taskId: 't-cas-keep', input: { expected_version: 1, title: 'Local keep', client_op_id: 'op-keep' } });
      await tasks.submitTaskUpdate({ client: h.client, outbox: h.state, taskId: 't-cas-take', input: { expected_version: 1, title: 'Local drop', client_op_id: 'op-take' } });
      await h.chApi.updateChannel('ch-edit', { description: 'stale topic', expected_version: 1, client_op_id: 'op-edit' });
      await swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Unknown outcome', clientOpId: 'm-unk', author: 'human:alice' });
      for (let i = 0; i < 150; i++) {
        const s = h.state.sync.peek();
        if (s.conflictCount === 3 && s.unknownCount === 1) break;
        await new Promise((r) => setTimeout(r, 20));
      }
      const keepCard = h.boardHost.querySelector('[data-task-id="t-cas-keep"]');
      const keepPreserved = keepCard?.textContent?.includes('Server keep v5') ?? false;
      const keepBadge = keepCard?.querySelector('[data-part="outbox-badge"]')?.textContent?.trim() ?? '';
      const chipBefore = h.chipInfo()?.full;
      h.topPane.querySelector('[data-part="sync-chip"]').click();
      await new Promise((r) => setTimeout(r, 20));
      const pop = document.getElementById('imp-wb-sync-queue');
      const badges = [...pop.querySelectorAll('[data-part="sync-item-badge"]')].map((b) => b.dataset.commitState + ':' + b.textContent);
      // Keep mine
      pop.querySelector('[data-op-id="op-keep"] [data-action="sync-keep-mine"]').click();
      // Take server
      pop.querySelector('[data-op-id="op-take"] [data-action="sync-take-server"]').click();
      // Edit & retry on channel.update
      pop.querySelector('[data-op-id="op-edit"] [data-action="sync-edit-retry"]').click();
      await new Promise((r) => setTimeout(r, 15));
      const ta = pop.querySelector('[data-op-id="op-edit"] [data-part="sync-edit-input"]');
      ta.value = 'merged topic';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      pop.querySelector('[data-op-id="op-edit"] [data-action="sync-edit-save"]').click();
      for (let i = 0; i < 100; i++) {
        const s = h.state.sync.peek();
        if (s.conflictCount === 0 && (s.visiblePendingCount ?? 0) === 0) break;
        await new Promise((r) => setTimeout(r, 20));
      }
      return { keepPreserved, keepBadge, chipBefore, badges, leftUnknown: h.state.sync.peek().unknownCount };
    })()`);
    assert.equal(cas['keepPreserved'], true, '409 must preserve newer server title');
    assert.equal(cas['keepBadge'], 'Needs review');
    assert.equal(cas['chipBefore'], '4 need review');
    assert.deepEqual(cas['badges'], ['review:Needs review', 'review:Needs review', 'review:Needs review', 'review:Needs review']);
    assert.equal(cas['leftUnknown'], 1);
    assert.equal(sim.tasks.get('t-cas-keep')?.title, 'Local keep');
    assert.equal(sim.tasks.get('t-cas-take')?.title, 'Server take v4');
    assert.equal(sim.channels.get('ch-edit')?.description, 'merged topic');

    // Resolve unknown via Check status once server reports committed.
    sim.probeOverrides.delete('m-unk');
    sim.committedOps.set('m-unk', { seq: ++sim.seq, outcome: { ok: true, head_seq: sim.seq, client_op_id: 'm-unk' } });
    const unkAfter = await evalJs<boolean>(`(async () => {
      const h = window.__h;
      const pop = document.getElementById('imp-wb-sync-queue');
      pop.querySelector('[data-op-id="m-unk"] [data-action="sync-check-status"]').click();
      for (let i = 0; i < 100 && h.state.sync.peek().unknownCount > 0; i++) await new Promise((r) => setTimeout(r, 20));
      h.topPane.querySelector('[data-part="sync-chip"]')?.click();
      await new Promise((r) => setTimeout(r, 20));
      return h.chipInfo() === null;
    })()`);
    assert.equal(unkAfter, true);

    // (e) Flywheel Undo: (1) queued op cancelled before send (0 POSTs); (2) already-sent op enqueues reopen inverse.
    sim.pathFaults.set('POST /api/flywheel/triage/bind-2', [{ kind: 'delay', ms: 140 }]);
    const undoRes = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      // Offline queued Undo on bind-1 -> 0 server POSTs
      h.mem.setFaults({ offline: true });
      for (let i = 0; i < 50 && h.state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));
      await h.fwCtrl.triage({ bindingId: 'bind-1', action: 'defer', expectedRevision: 'rv-1' });
      const offChipText = h.fwHost.querySelector('.fw-queued-chip[data-binding-id="bind-1"] .fw-queued-chip-label')?.textContent?.trim() ?? '';
      h.fwHost.querySelector('.fw-queued-chip[data-binding-id="bind-1"] [data-attention-action="undo-queued"]').click();
      for (let i = 0; i < 100 && h.state.outbox.peek().some((e) => e.status !== 'acked'); i++) await new Promise((r) => setTimeout(r, 15));
      const unackedAfterCancel = h.state.outbox.peek().filter((e) => e.status !== 'acked').map((e) => e.clientOpId + ':' + e.status);
      const cancelledEmpty = unackedAfterCancel.length === 0 && !h.state.outbox.peek().some((e) => e.action?.payload?.binding_id === 'bind-1');

      // Live already-sent Undo on bind-2 via Undo toast -> enqueues reopen inverse after inflight defer.
      h.mem.clearFaults();
      for (let i = 0; i < 50 && h.state.sync.peek().phase !== 'live'; i++) await new Promise((r) => setTimeout(r, 10));
      document.querySelectorAll('imp-toast').forEach((t) => t.remove());
      const r2 = await h.fwCtrl.triage({ bindingId: 'bind-2', action: 'defer', expectedRevision: 'rv-2' });
      for (let i = 0; i < 100; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === r2.clientOpId);
        if (e && e.status === 'inflight') break;
        await new Promise((r) => setTimeout(r, 5));
      }
      const undoToast = [...document.querySelectorAll('imp-toast')].find((t) => t.hasAttribute('undo') || t.querySelector('[data-part="undo"]'));
      const triggered = undoToast?.triggerUndo ? undoToast.triggerUndo() : (undoToast?.querySelector('button')?.click(), true);
      for (let i = 0; i < 150 && h.state.outbox.peek().some((e) => e.status !== 'acked'); i++) await new Promise((r) => setTimeout(r, 20));
      return { offChipText, cancelledEmpty, unackedAfterCancel, triggered };
    })()`);
    assert.match(String(undoRes['offChipText']), /Queued offline/);
    assert.equal(undoRes['cancelledEmpty'], true, `unacked left: ${JSON.stringify(undoRes['unackedAfterCancel'])}`);
    assert.equal(undoRes['triggered'], true);
    assert.equal(sim.fwPosts.filter((p) => p.bindingId === 'bind-1').length, 0, 'queued Undo must not hit server');
    assert.deepEqual(
      sim.fwPosts.filter((p) => p.bindingId === 'bind-2').map((p) => p.action),
      ['defer', 'reopen'],
      'already-sent Undo enqueues reopen inverse strictly after defer',
    );
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-2')?.status, 'pending');

    await evalJs('window.__h.dispose(); delete window.__h;');
    assert.deepEqual(errors, [], `unexpected errors: ${errors.join('; ')}`);
  });

  it('3. mid-flush Page.reload, hard-offline + one-way gating, and sign-out/principal/store isolation', async () => {
    resetSim();
    errors.length = 0;
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
    await navigateFresh();

    // (a) Mid-flush reload: m-reload-1 commits on server & hangs (inflight in IDB); remaining 5 writes stay queued in IDB.
    sim.opFaults.set('m-reload-1', [{ kind: 'drop-ack' }]);
    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp1_a',
      user: 'alice',
      attemptTimeoutMs: 10_000,
      retryBaseMs: 40,
      randomVal: 0.2,
    }));
    await waitUntil(() => evalJs<boolean>(`Boolean(document.querySelector('#sp1-fw imp-flywheel-view[data-load-state="content"]'))`), 'reload harness hydrated');

    const preReload = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { swarmBus, swarmRx, tasks, wbFeedback } = window.__sp1;
      await swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Inflight before reload', clientOpId: 'm-reload-1', author: 'human:alice' });
      const rx = swarmRx.createSwarmReactionsController({ host: h.rowStage, state: h.state, hubKey: h.bus, getSelfId: () => 'alice', signal: h.ac.signal });
      await rx.toggle('msg-m-reload-1', '🚀');
      await h.chApi.createChannel({ name: 'reload-ch', description: 'kept', client_op_id: 'ch-reload-1' });
      await tasks.submitTaskCreate({ client: h.client, outbox: h.state, input: { id: 't-reload-1', title: 'Survives reload', status: 'in_progress', client_op_id: 'tc-reload-1' } });
      await wbFeedback.enqueueFeedbackSubmit({ state: h.state, cache: h.cache, req: { clientOpId: 'fb-reload-1', title: 'Reload fb', body: '', images: [], context: null } });
      await h.fwCtrl.triage({ bindingId: 'bind-3', action: 'defer', expectedRevision: 'rv-3' });
      return { count: h.state.outbox.peek().length };
    })()`);
    assert.equal(preReload['count'], 6);
    await waitUntil(() => sim.committedOps.has('m-reload-1'), 'm-reload-1 committed on server mid-flush');

    // Hard reload right in the middle of the hung flush!
    const preReloadNonce = await evalJs<string>('String(window.__sp1Nonce ?? "")');
    await send('Page.reload', { ignoreCache: true });
    await waitReady(preReloadNonce);
    closeHung();

    // First verify optimistic state survives reload while still offline (0 lost writes), then go live & drain.
    const postOffline = await evalJs<{ phase: string; outboxCount: number }>(mountHarnessJs({
      instanceId: 'inst_sp1_a',
      user: 'alice',
      attemptTimeoutMs: 5_000,
      retryBaseMs: 40,
      startOffline: true,
      randomVal: 0.2,
    }));
    assert.equal(postOffline.outboxCount, 6, 'all 6 uncommitted writes survived mid-flush reload');
    const offlineCheck = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { swarmOutbox } = window.__sp1;
      await new Promise((r) => setTimeout(r, 40));
      const boardHasTask = h.boardHost.textContent?.includes('Survives reload') ?? false;
      const chLabel = swarmOutbox.getChannelPendingLabel(h.state, 'reload-ch');
      const chip = h.chipInfo();
      // Hard-offline: one-way channel delete & one-way mutate rejected fail-closed.
      const delRes = await h.chApi.deleteChannel('ch-edit');
      let oneWayCode = '';
      try {
        await h.state.enqueue({ clientOpId: 'ow-1', door: 'one-way', ops: [{ PutNode: { id: 'x', tags: ['n'], body: {} } }] });
      } catch (e) { oneWayCode = e?.code || String(e); }
      return { boardHasTask, chLabel, chip, delCode: delRes.code, oneWayCode };
    })()`);
    assert.equal(offlineCheck['boardHasTask'], true);
    assert.equal(offlineCheck['chLabel'], 'Queued');
    assert.equal((offlineCheck['chip'] as { kind: string })?.kind, 'offline');
    assert.match((offlineCheck['chip'] as { full: string })?.full ?? '', /6 queued/);
    assert.equal(offlineCheck['delCode'], 'E_OFFLINE_ONE_WAY');
    assert.equal(offlineCheck['oneWayCode'], 'E_OFFLINE_ONE_WAY');

    // Also enqueue one message under real CDP hard-offline emulation, then reconnect and drain everything.
    await send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    const hardOffChip = await evalJs<string>(`(async () => {
      const h = window.__h;
      await window.__sp1.swarmBus.enqueueSwarmMessage(h.state, h.bus, { text: 'Hard offline msg', clientOpId: 'm-hard-off', author: 'human:alice' });
      return h.chipInfo()?.full ?? '';
    })()`);
    assert.match(hardOffChip, /7 queued/);

    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await evalJs(`window.__h.mem.clearFaults();`);
    await waitUntil(() => evalJs<boolean>(`window.__h.state.sync.peek().phase === 'live' && window.__h.state.outbox.peek().every((e) => e.status === 'acked')`), 'all 7 post-reload writes drained');

    assert.equal(sim.attempts.get('m-reload-1'), 1, 'mid-flush committed op settled via probeOp with 0 duplicate POST');
    assert.ok(sim.probes.includes('m-reload-1'));
    assert.equal(sim.channels.has('reload-ch'), true);
    assert.equal(sim.tasks.has('t-reload-1'), true);
    assert.equal(sim.feedbacks.some((f) => f.clientOpId === 'fb-reload-1'), true);
    assert.equal(sim.bindings.find((b) => b.binding_id === 'bind-3')?.status, 'deferred');
    assert.equal(sim.committedOps.has('m-hard-off'), true);

    // (b) Principal, store, and sign-out isolation.
    const iso = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { idbMod, swMod, wb } = window.__sp1;
      const alice = wb.computePrincipalHash('alice', true);
      const bob = wb.computePrincipalHash('bob', true);
      h.mem.setFaults({ offline: true });
      for (let i = 0; i < 50 && h.state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));
      await h.state.enqueue({ clientOpId: 'alice-secret', door: 'two-way', ops: [{ PutNode: { id: 'ns', tags: ['message'], body: { body: 'private' } } }] });

      const dbBob = idbMod.createIdbStorage({ instanceId: 'inst_sp1_a', principalHash: bob, storeId: 'default' });
      const dbStore2 = idbMod.createIdbStorage({ instanceId: 'inst_sp1_a', principalHash: alice, storeId: 'store-2' });
      const dbSib = idbMod.createIdbStorage({ instanceId: 'inst_sp1_b', principalHash: alice, storeId: 'default' });
      const bobCount = (await dbBob.load()).outbox.length;
      const store2Count = (await dbStore2.load()).outbox.length;
      await dbSib.saveLocal('keep', 'yes');
      dbBob.close(); dbStore2.close(); dbSib.close();

      await caches.open(swMod.versionCacheName('v1', 'inst_sp1_a'));
      await caches.open(swMod.versionCacheName('v1', 'inst_sp1_b'));
      localStorage.setItem('imp.wb.v2:inst_sp1_a:session', '{"a":1}');
      localStorage.setItem('imp.wb.v2:inst_sp1_b:session', '{"b":1}');
      h.dispose();
      delete window.__h;

      await wb.performInstanceSignOut({
        instanceId: 'inst_sp1_a',
        basePath: '',
        unregisterSw: false,
        logoutFetch: (sig) => fetch('/api/auth/logout?mode=sp1', { method: 'POST', signal: sig }),
        waitForLogout: true,
      });
      const dbs = (await indexedDB.databases()).map((d) => d.name || '');
      const cks = await caches.keys();
      return {
        bobCount, store2Count,
        hasADb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp1_a:')),
        hasBDb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp1_b:')),
        hasACache: cks.some((k) => k.startsWith('imp-sw-v2:inst_sp1_a:')),
        hasBCache: cks.includes(swMod.versionCacheName('v1', 'inst_sp1_b')),
        lsA: localStorage.getItem('imp.wb.v2:inst_sp1_a:session'),
        lsB: localStorage.getItem('imp.wb.v2:inst_sp1_b:session'),
      };
    })()`);
    assert.equal(iso['bobCount'], 0, 'sibling principal cannot see alice outbox');
    assert.equal(iso['store2Count'], 0, 'sibling store cannot see default outbox');
    assert.equal(iso['hasADb'], false, 'sign-out wipes inst_sp1_a IDB');
    assert.equal(iso['hasBDb'], true, 'sign-out spares sibling instance IDB');
    assert.equal(iso['hasACache'], false);
    assert.equal(iso['hasBCache'], true);
    assert.equal(iso['lsA'], null);
    assert.equal(iso['lsB'], '{"b":1}');
    assert.ok(sim.logoutHits.includes('sp1'));
    assert.deepEqual(errors, [], `unexpected errors: ${errors.join('; ')}`);
  });
});
