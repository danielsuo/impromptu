// Real headless Chrome CDP E2E suite for SP-3 Views outbox-first writes & immediate (0 ms) Pending
// status (specs/offline.md, specs/views.md).
// Exercises compiled dist/ bundles, real /api/views/* + /api/ops/{client_op_id} HTTP endpoints,
// real partitioned IndexedDB, Web Locks, and Page.reload at 1440x900 and 443x862 across:
//   - Frame-0 Pending (0 ms, zero grace delay, CLS <= 0.01, 0px overflow) -> server commit on
//     healthy & high-latency writes across Dashboard tiles, Catalog rows, Host header, Annotations,
//     Saved filters, View-owned records, and #pane-topbar Sync & Queue
//   - Black-holed stall timeout (Pending -> Queued -> recover)
//   - Causal create -> 3x coalesced move/resize on stalled connection -> Page.reload persistence ->
//     deterministic server-ID substitution via /api/ops/{opId} -> 0 duplicate tiles or snap-back
//   - Dropped-ack probeOp dedupe with 0 duplicate instances and 0 duplicate view-owned records
//   - 409 E_CAS_CONFLICT -> Needs review (data-commit-state="review") & unknown state
//   - Hard-offline enqueue -> reconnect drain, pre-send Undo cancellation (0 POSTs)
//   - one-way class delete & staged widening still gated offline (E_OFFLINE_ONE_WAY, 0 POSTs),
//     Ring 3b/tainted views enqueue 0 ops (E_TAINT_BLOCKED), and sign-out/principal/store isolation.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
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
  if (clean.startsWith('/views/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/views/ui', rest) : resolve(REPO_ROOT, 'packages/views/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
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
<meta name="imp-instance-id" content="inst_sp3_a" />
<link rel="icon" href="data:," />
<link rel="stylesheet" href="/dist/theme.css" />
<link rel="stylesheet" href="/dist/boot.css" />
<link rel="stylesheet" href="/components/icon.css" />
<link rel="stylesheet" href="/components/badge.css" />
<link rel="stylesheet" href="/components/button.css" />
<link rel="stylesheet" href="/components/callout.css" />
<link rel="stylesheet" href="/components/checkbox.css" />
<link rel="stylesheet" href="/components/confirm_gate.css" />
<link rel="stylesheet" href="/components/dialog.css" />
<link rel="stylesheet" href="/components/filter_box.css" />
<link rel="stylesheet" href="/components/grid.css" />
<link rel="stylesheet" href="/components/input.css" />
<link rel="stylesheet" href="/components/markdown.css" />
<link rel="stylesheet" href="/components/popover.css" />
<link rel="stylesheet" href="/components/scroll.css" />
<link rel="stylesheet" href="/components/select.css" />
<link rel="stylesheet" href="/components/sheet.css" />
<link rel="stylesheet" href="/components/skeleton.css" />
<link rel="stylesheet" href="/components/stack.css" />
<link rel="stylesheet" href="/components/state_card.css" />
<link rel="stylesheet" href="/components/tabs.css" />
<link rel="stylesheet" href="/components/textarea.css" />
<link rel="stylesheet" href="/components/toast.css" />
<link rel="stylesheet" href="/workbench/shell.css" />
<link rel="stylesheet" href="/workbench/topbar.css" />
<link rel="stylesheet" href="/views/views.css" />
<style>
  html, body { margin: 0; padding: 0; width: 100%; background: var(--imp-surface-1); color: var(--imp-fg); overflow-x: clip; }
  #app { display: flex; flex-direction: column; width: 100%; min-height: 100vh; }
  #pane-topbar { width: 100%; position: relative; }
  #sp3-split { display: flex; flex-direction: row; gap: 8px; width: 100%; height: 640px; }
  #sp3-catalog { flex: 1 1 50%; height: 100%; overflow: hidden; min-width: 0; }
  #sp3-host { flex: 1 1 50%; height: 100%; overflow: hidden; min-width: 0; }
  @media (max-width: 767px) {
    #sp3-split { flex-direction: column; height: 780px; }
    #sp3-catalog { flex: 0 0 360px; height: 360px; }
    #sp3-host { flex: 1 1 0; height: auto; }
  }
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
import * as viewsIndex from '/views/index.js';
import * as viewsApi from '/views/views_api.js';
import * as viewsDialogs from '/views/views_dialogs.js';
import * as viewsCatalog from '/views/views_catalog.js';
import * as viewsHost from '/views/views_host.js';
import * as viewsDashboard from '/views/views_dashboard.js';
window.__sp3Nonce = Math.random().toString(36).slice(2) + ':' + Date.now();
window.__sp3 = {
  idbMod, stateMod, storeMod, swMod, memMod, reactive, clientMod, dispatchMod, doorsMod, widgetsMod, themeMod,
  wb, viewsIndex, viewsApi, viewsDialogs, viewsCatalog, viewsHost, viewsDashboard,
};
</script></body></html>`;

type OpFault =
  | { kind: 'delay'; ms: number }
  | { kind: 'blackhole' }
  | { kind: 'drop-ack' }
  | { kind: '503'; retryAfter?: string }
  | { kind: '409-unknown' }
  | { kind: 'hold'; key: string };

interface SimViewsState {
  seq: number;
  forceProbeSeq: number | null;
  instSeq: number;
  opFaults: Map<string, OpFault[]>;
  pathFaults: Map<string, OpFault[]>;
  probeOverrides: Map<string, 'unknown' | 'pending' | 'not_found'>;
  committedOps: Map<string, { seq: number; outcome: Record<string, unknown> }>;
  rejectedOps: Map<string, { status: number; outcome: Record<string, unknown> }>;
  attempts: Map<string, number>;
  posts: Array<{ method: string; path: string; opId: string; body: Record<string, unknown> }>;
  probes: string[];
  order: string[];
  held: Map<string, () => void>;
  openHung: Set<ServerResponse>;
  classes: Array<Record<string, unknown>>;
  instances: Map<string, Record<string, unknown>>;
  annotations: Map<string, Record<string, unknown>>;
  savedFilters: Map<string, Record<string, unknown>>;
  records: Map<string, Record<string, unknown>>;
  logoutHits: string[];
}

function mkClassRecord(slug: string, title: string, extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    node_version: 1,
    owner: 'human:alice',
    updated_at_ms: Date.now() - 5_000,
    class: {
      id: `vc_${slug}`,
      slug,
      title,
      description: `${title} view`,
      icon: 'eye',
      origin: 'user',
      paradigm: 'imp.markdown@1',
      class_version: 1,
      lkg_version: 1,
      spec: { v: 1, title, content: `## ${title}\n\nReady.`, empty_label: 'Empty' },
      spec_sha256: 'a'.repeat(64),
      params_schema: { scope: { type: 'string', default: 'all' } },
      capabilities: { capabilities: ['ui.read', 'state.read:views'] },
      granted_manifest: { capabilities: ['ui.read', 'state.read:views'] },
      data_ownership: {
        shared_reads: [{ kind: 'nodes', tags: ['task'] }],
        owned_data: {
          annotations_enabled: true,
          saved_filters_enabled: true,
          record_collections: [{ name: 'items', schema_version: 1, fields: { title: 'string' } }],
        },
      },
      supported_surfaces: ['grid', 'pane', 'page'],
      default_size_slot: 'md',
      ring: 'ring3a',
      trust: 'sandboxed',
      tainted: false,
      lifecycle: 'active',
      ...extra,
    },
  };
}

function mkInstRecord(
  id: string,
  classId: string,
  placement: Record<string, unknown> = {},
  instExtra: Record<string, unknown> = {},
  nodeVersion = 1,
): Record<string, unknown> {
  return {
    node_version: nodeVersion,
    owner: 'human:alice',
    updated_at_ms: Date.now() - 3_000,
    instance: {
      id,
      class_id: classId,
      upgrade_policy: 'follow_latest',
      surface: 'grid',
      placement: { workbench_id: 'default', order: 0, size_slot: 'md', pinned: false, ...placement },
      param_values: { scope: 'all' },
      filter_state: {},
      lifecycle: 'active',
      ...instExtra,
    },
  };
}

function createSim(): SimViewsState {
  const clsOps = mkClassRecord('ops-grid', 'Ops Grid');
  const clsTainted = mkClassRecord('repo-tainted', 'Repo Tainted', { origin: 'workspace_repo', ring: 'ring3b', tainted: true });
  const clsStaged = mkClassRecord('staged-view', 'Staged View', { staged_version: 2 });
  return {
    seq: 1,
    instSeq: 10,
    opFaults: new Map(),
    pathFaults: new Map(),
    forceProbeSeq: null,
    probeOverrides: new Map(),
    committedOps: new Map(),
    rejectedOps: new Map(),
    attempts: new Map(),
    posts: [],
    probes: [],
    order: [],
    held: new Map(),
    openHung: new Set(),
    classes: [clsOps, clsTainted, clsStaged],
    instances: new Map([
      ['vi_existing', mkInstRecord('vi_existing', 'vc_ops-grid', { order: 0, grid: { col_span: 1, row_span: 1 } }, {}, 2)],
      ['vi_cas', mkInstRecord('vi_cas', 'vc_ops-grid', { order: 1, grid: { col_span: 1, row_span: 1 } }, { title_override: 'Server v5' }, 5)],
      ['vi_tainted', mkInstRecord('vi_tainted', 'vc_repo-tainted', { order: 2 }, {}, 1)],
    ]),
    annotations: new Map(),
    savedFilters: new Map(),
    records: new Map(),
    logoutHits: [],
  };
}

describe('SP-3 Views spotty-network outbox-first & immediate (0 ms) Pending CDP', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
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
    for (const r of sim.openHung) if (!r.destroyed) r.destroy();
    sim.openHung.clear();
  };
  const resetSim = () => { closeHung(); sim = createSim(); };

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
    for (let i = 0; i < 160; i++) {
      const ok = await evalJs<boolean>(
        `Boolean(window.__sp3) && window.__sp3Nonce !== ${JSON.stringify(prevNonce)} && (${JSON.stringify(wantNav)} === '' || location.search === ${JSON.stringify(wantNav)})`,
      ).catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.fail(`timed out waiting for window.__sp3 (errors: ${errors.join('; ')})`);
  };
  const navigateFresh = async (): Promise<void> => {
    const prev = await evalJs<string>('String(window.__sp3Nonce ?? "")').catch(() => '');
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
    for (const key of [`${method} ${path}`, `${method} ${path.replace(/\/vi_[^/]+/, '/:id')}`]) {
      const byPath = sim.pathFaults.get(key);
      if (byPath && byPath.length > 0) return byPath.shift();
    }
    return undefined;
  };

  const hangResponse = (req: IncomingMessage, res: ServerResponse) => {
    sim.openHung.add(res);
    const onClose = () => { sim.openHung.delete(res); };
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
      const applyPreFault = async (fault: OpFault | undefined, opId = ''): Promise<'continue' | 'stop' | 'drop-ack'> => {
        if (!fault) return 'continue';
        if (fault.kind === '503') {
          json(503, { ok: false, error: 'Service unavailable' }, fault.retryAfter ? { 'retry-after': fault.retryAfter } : undefined);
          return 'stop';
        }
        if (fault.kind === '409-unknown') {
          if (opId) sim.probeOverrides.set(opId, 'unknown');
          json(409, {
            ok: false,
            code: 'E_OP_UNKNOWN',
            status: 'unknown',
            client_op_id: opId,
            error: 'operation outcome is unknown after disconnect or server restart',
          });
          return 'stop';
        }
        if (fault.kind === 'blackhole') { hangResponse(req, res); return 'stop'; }
        if (fault.kind === 'delay') { await new Promise((r) => setTimeout(r, fault.ms)); return res.destroyed ? 'stop' : 'continue'; }
        if (fault.kind === 'hold') { await new Promise<void>((r) => sim.held.set(fault.key, r)); return res.destroyed ? 'stop' : 'continue'; }
        return 'drop-ack';
      };

      if (path === '/') { res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-store' }); res.end(HTML); return; }
      if (path === '/favicon.ico') { res.writeHead(204); res.end(); return; }
      if (path === '/api/auth/logout' && method === 'POST') {
        sim.logoutHits.push(u.searchParams.get('mode') ?? 'online');
        return json(200, { ok: true });
      }
      if (path.startsWith('/api/ops/') && method === 'GET') {
        const opId = decodeURIComponent(path.slice('/api/ops/'.length));
        sim.probes.push(opId);
        const ov = sim.probeOverrides.get(opId);
        if (ov === 'unknown') return json(200, { status: 'unknown', client_op_id: opId });
        if (ov === 'pending') return json(200, { status: 'pending', client_op_id: opId });
        if (ov === 'not_found') return json(404, { code: 'E_OP_NOT_FOUND', error: 'not found' });
        const hit = sim.committedOps.get(opId);
        if (hit) return json(200, { status: 'committed', client_op_id: opId, seq: sim.forceProbeSeq ?? hit.seq, outcome: hit.outcome });
        const rej = sim.rejectedOps.get(opId);
        if (rej) return json(200, { status: 'rejected', client_op_id: opId, outcome: rej.outcome });
        return json(404, { code: 'E_OP_NOT_FOUND', error: 'not found' });
      }
      if (path === '/api/views/classes' && method === 'GET') {
        return json(200, { classes: sim.classes, truncated: false });
      }
      if (path.startsWith('/api/views/classes/') && path.endsWith('/delete-plan') && method === 'GET') {
        const id = decodeURIComponent(path.slice('/api/views/classes/'.length, -'/delete-plan'.length));
        const cls = sim.classes.find((c) => (c['class'] as Record<string, unknown>)['id'] === id);
        if (!cls) return json(404, { error: 'not found' });
        return json(200, {
          class_id: id, slug: (cls['class'] as Record<string, unknown>)['slug'], node_version: cls['node_version'],
          plan_hash: 'plan_h1', live_instances: [], owned_triggers: [], shared_reads_untouched: [],
          owned_data_summary: { view_records: 0, view_annotations: 0, view_saved_filters: 0, view_rollups: 0, view_revisions: 1, estimated_bytes: 0, markdown_paths: [] },
          confirm: { title: 'Delete view', summary: 'Delete view', blast_radius: '0 instances', confirm_label: 'Delete' },
        });
      }
      if (path.startsWith('/api/views/classes/') && method === 'GET') {
        const id = decodeURIComponent(path.slice('/api/views/classes/'.length));
        const cls = sim.classes.find((c) => (c['class'] as Record<string, unknown>)['id'] === id);
        if (!cls) return json(404, { error: 'not found' });
        return json(200, { record: cls, revisions: [], mirror_state: 'disabled' });
      }
      if (path === '/api/views/instances' && method === 'GET') {
        return json(200, { instances: [...sim.instances.values()], truncated: false });
      }
      if (path === '/api/views/annotations' && method === 'GET') {
        return json(200, { annotations: [...sim.annotations.values()], total_class_annotations: sim.annotations.size, truncated: false });
      }
      if (path === '/api/views/saved-filters' && method === 'GET') {
        return json(200, { saved_filters: [...sim.savedFilters.values()], total_class_saved_filters: sim.savedFilters.size, truncated: false });
      }
      if (path === '/api/views/records' && method === 'GET') {
        return json(200, { records: [...sim.records.values()], total_class_rows: sim.records.size, truncated: false });
      }
      if (path === '/api/views/rollups' && method === 'GET') return json(200, { rollups: [], truncated: false });
      if (path === '/api/views/triggers' && method === 'GET') return json(200, { triggers: [], truncated: false });
      if (path === '/api/views/render' && method === 'GET') {
        return json(200, { paradigm: 'imp.markdown@1', title: 'Ops Grid', markdown: '## Ops Grid\n\nLive.', empty_label: 'Empty', tainted: false });
      }

      if (path.startsWith('/api/views/') && method === 'POST') {
        const raw = (await readRaw(req)).toString('utf8');
        const body = raw ? (JSON.parse(raw) as Record<string, unknown>) : {};
        const opId = String(req.headers['idempotency-key'] ?? body['client_op_id'] ?? '');
        sim.posts.push({ method, path, opId, body });
        sim.attempts.set(opId, (sim.attempts.get(opId) ?? 0) + 1);
        const step = await applyPreFault(popFault(opId, method, path), opId);
        if (step === 'stop') return;
        const prev = opId ? sim.committedOps.get(opId) : undefined;
        if (prev) {
          if (step === 'drop-ack') { hangResponse(req, res); return; }
          return json(200, { ...prev.outcome, deduped: true });
        }
        const commit = (outcome: Record<string, unknown>, label: string) => {
          const seq = ++sim.seq;
          const out = { ...outcome, seq, client_op_id: opId, deduped: false };
          if (opId) sim.committedOps.set(opId, { seq, outcome: out });
          sim.order.push(label);
          if (step === 'drop-ack') { hangResponse(req, res); return; }
          return json(200, out);
        };
        const rejectCas = (exp: number, actual: number) => {
          const outcome = { ok: false, code: 'E_CAS_CONFLICT', error: `CAS conflict: expected ${exp}, got ${actual}`, http_status: 409, server_version: actual };
          if (opId) sim.rejectedOps.set(opId, { status: 409, outcome });
          return json(409, outcome);
        };

        if (path === '/api/views/instances') {
          const id = `vi_srv_${++sim.instSeq}`;
          const rec = mkInstRecord(
            id,
            String(body['class_id'] ?? 'vc_ops-grid'),
            {
              workbench_id: String(body['workbench_id'] ?? 'default'),
              order: typeof body['order'] === 'number' ? body['order'] : sim.instances.size,
              ...(body['page_slug'] ? { page_slug: body['page_slug'] } : {}),
              ...(body['page_nav'] ? { page_nav: body['page_nav'] } : {}),
              ...(body['grid'] ? { grid: body['grid'] } : { grid: { col_span: 1, row_span: 1 } }),
            },
            { surface: String(body['surface'] ?? 'grid') },
            1,
          );
          sim.instances.set(id, rec);
          return commit(rec, `inst.create:${id}`);
        }
        const moveM = /^\/api\/views\/instances\/([^/]+)\/move$/.exec(path);
        if (moveM) {
          const id = decodeURIComponent(moveM[1]!);
          const cur = sim.instances.get(id);
          if (!cur) return json(404, { error: `instance ${id} not found` });
          const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
          const ver = Number(cur['node_version']);
          if (exp !== undefined && exp !== ver) return rejectCas(exp, ver);
          const ci = cur['instance'] as Record<string, unknown>;
          const cp = ci['placement'] as Record<string, unknown>;
          const td: Record<string, unknown> = { ...((cp['tier_deltas'] as Record<string, unknown>) ?? {}) };
          if (body['tier_deltas'] && typeof body['tier_deltas'] === 'object') {
            for (const [k, v] of Object.entries(body['tier_deltas'] as Record<string, unknown>)) {
              td[k] = { ...((td[k] as Record<string, unknown>) ?? {}), ...(v as Record<string, unknown>) };
            }
          }
          if (typeof body['clear_tier'] === 'string') delete td[body['clear_tier']];
          const next = {
            ...cur,
            node_version: ver + 1,
            instance: {
              ...ci,
              ...(typeof body['surface'] === 'string' ? { surface: body['surface'] } : {}),
              placement: {
                ...cp,
                ...(typeof body['order'] === 'number' ? { order: body['order'] } : {}),
                ...(typeof body['page_slug'] === 'string' ? { page_slug: body['page_slug'] } : {}),
                ...(typeof body['page_nav'] === 'string' ? { page_nav: body['page_nav'] } : {}),
                ...(Object.keys(td).length ? { tier_deltas: td } : {}),
              },
            },
          };
          sim.instances.set(id, next);
          return commit({ record: next }, `inst.move:${id}`);
        }
        const delInstM = /^\/api\/views\/instances\/([^/]+)\/delete$/.exec(path);
        if (delInstM) {
          const id = decodeURIComponent(delInstM[1]!);
          const cur = sim.instances.get(id);
          if (!cur) return json(404, { error: `instance ${id} not found` });
          const ver = Number(cur['node_version']);
          const lc = body['restore'] === true ? 'active' : body['force_close'] === true ? 'closed' : 'soft_closed';
          const next = { ...cur, node_version: ver + 1, instance: { ...(cur['instance'] as Record<string, unknown>), lifecycle: lc } };
          sim.instances.set(id, next);
          return commit({ record: next }, `inst.delete:${id}:${lc}`);
        }
        const updInstM = /^\/api\/views\/instances\/([^/]+)$/.exec(path);
        if (updInstM) {
          const id = decodeURIComponent(updInstM[1]!);
          const cur = sim.instances.get(id);
          if (!cur) return json(404, { error: `instance ${id} not found` });
          const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
          const ver = Number(cur['node_version']);
          if (exp !== undefined && exp !== ver) return rejectCas(exp, ver);
          const ci = cur['instance'] as Record<string, unknown>;
          const next = {
            ...cur,
            node_version: ver + 1,
            instance: {
              ...ci,
              ...(typeof body['title_override'] === 'string' ? { title_override: body['title_override'] } : {}),
              ...(body['filter_state'] ? { filter_state: body['filter_state'] } : {}),
              ...(body['param_values'] ? { param_values: body['param_values'] } : {}),
            },
          };
          sim.instances.set(id, next);
          return commit(next, `inst.update:${id}`);
        }
        if (path === '/api/views/annotations') {
          const id = String(body['annotation_id'] ?? `vann_${sim.annotations.size + 1}`);
          const item = { node_version: 1, owner: 'human:alice', annotation: { ...body, id, lifecycle: 'active', created_at_ms: Date.now(), updated_at_ms: Date.now() } };
          sim.annotations.set(id, item);
          return commit({ item }, `ann.save:${id}`);
        }
        const delAnnM = /^\/api\/views\/annotations\/([^/]+)\/delete$/.exec(path);
        if (delAnnM) {
          const id = decodeURIComponent(delAnnM[1]!);
          sim.annotations.delete(id);
          return commit({ deleted: true, annotation_id: id }, `ann.delete:${id}`);
        }
        if (path === '/api/views/saved-filters') {
          const id = String(body['filter_id'] ?? `vsf_${sim.savedFilters.size + 1}`);
          const item = { node_version: 1, owner: 'human:alice', saved_filter: { ...body, id, lifecycle: 'active', created_at_ms: Date.now(), updated_at_ms: Date.now() } };
          sim.savedFilters.set(id, item);
          return commit({ item }, `sf.save:${id}`);
        }
        const delSfM = /^\/api\/views\/saved-filters\/([^/]+)\/delete$/.exec(path);
        if (delSfM) {
          const id = decodeURIComponent(delSfM[1]!);
          sim.savedFilters.delete(id);
          return commit({ deleted: true, filter_id: id }, `sf.delete:${id}`);
        }
        if (path === '/api/views/records') {
          const id = String(body['record_id'] ?? `vrec_${sim.records.size + 1}`);
          const item = { node_version: 1, owner: 'human:alice', record: { ...body, id, schema_version: 1, lifecycle: 'active', created_at_ms: Date.now(), updated_at_ms: Date.now() } };
          sim.records.set(id, item);
          return commit({ item }, `rec.save:${id}`);
        }
        const delRecM = /^\/api\/views\/records\/([^/]+)\/delete$/.exec(path);
        if (delRecM) {
          const id = decodeURIComponent(delRecM[1]!);
          sim.records.delete(id);
          return commit({ deleted: true, record_id: id }, `rec.delete:${id}`);
        }
        return json(404, { error: `unhandled views post ${path}` });
      }

      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) { res.writeHead(404); res.end(`not found: ${path}`); return; }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream', 'cache-control': 'no-store' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-offline-sp3-cdp-'));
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

  const mountHarnessJs = (opts: {
    instanceId: string;
    user: string;
    storeId?: string;
    attemptTimeoutMs: number;
    retryBaseMs: number;
    startOffline?: boolean;
    initialTab?: 'catalog' | 'dashboard';
    initialViewId?: string;
    initialSection?: 'preview' | 'configure' | 'inspect';
  }) => `(async () => {
    const cfg = ${JSON.stringify(opts)};
    const {
      idbMod, stateMod, storeMod, memMod, reactive, clientMod, dispatchMod, doorsMod,
      widgetsMod, themeMod, wb, viewsIndex, viewsApi, viewsDialogs, viewsCatalog, viewsHost,
    } = window.__sp3;
    if (window.__h) { window.__h.dispose(); delete window.__h; }
    const app = document.getElementById('app');
    app.replaceChildren();
    document.querySelectorAll('imp-toast, #imp-wb-sync-queue, imp-dialog').forEach((e) => e.remove());

    const topPane = Object.assign(document.createElement('header'), { id: 'pane-topbar' });
    const split = Object.assign(document.createElement('div'), { id: 'sp3-split' });
    const catHost = Object.assign(document.createElement('div'), { id: 'sp3-catalog' });
    const hostPane = Object.assign(document.createElement('div'), { id: 'sp3-host' });
    split.append(catHost, hostPane);
    app.append(topPane, split);

    const ac = new AbortController();
    const storeId = cfg.storeId || 'default';
    const principalHash = wb.computePrincipalHash(cfg.user, true);
    const idb = idbMod.createIdbStorage({ instanceId: cfg.instanceId, principalHash, storeId, indexedDB, signal: ac.signal });
    const cache = wb.createOfflineCache({ idb, isOnline: () => state.sync.peek().phase === 'live' });
    const storage = wb.createWorkbenchIdbStateStorage({
      idb, indexedDB, caches, offlineCache: cache, storeId,
      allowLegacyMigration: false, getActiveViewId: () => 'views',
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
      commit: (req, sig) => mem.commit(req, sig),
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
      random: () => 0.25,
      url: null,
    });
    const client = clientMod.createImpClient({ baseUrl: location.origin, instanceId: cfg.instanceId });
    const dispatcher = dispatchMod.createDispatcher({
      confirmSeal: doorsMod.createConfirmSeal({ present: async () => ({ confirmed: true }) }),
    });
    const viewSig = reactive.signal('views');
    const pinnedSig = reactive.signal(['chat', 'views']);
    const unpinnedSig = reactive.signal([]);
    const canUnpinSig = reactive.signal(true);
    const navHost = {
      pinned: pinnedSig,
      unpinned: unpinnedSig,
      canUnpin: canUnpinSig,
      setPinned: (id, pin, o) => {
        if (pin && !pinnedSig.peek().includes(id)) pinnedSig.value = [...pinnedSig.peek(), id];
        if (!pin) pinnedSig.value = pinnedSig.peek().filter((x) => x !== id);
        if (o?.commit) void o.commit(ac.signal);
        return { changed: true };
      },
    };
    const widgetHost = {
      client,
      state,
      offlineCache: cache,
      document,
      signal: ac.signal,
      view: viewSig,
      nav: navHost,
      getStoreId: () => storeId,
      getViewerUserName: () => cfg.user,
      registerActionExecutor: (kind, fn, sig) => state.registerActionExecutor(kind, fn, sig),
      navigate: (next) => {
        const cur = { ...paramsSig.peek() };
        for (const [k, v] of Object.entries(next)) {
          if (v === null || v === undefined) delete cur[k];
          else cur[k] = v;
        }
        paramsSig.value = cur;
      },
      refreshPages: async () => {},
    };
    const registry = widgetsMod.createWidgetRegistry({
      state, theme: reactive.signal(themeMod.resolveTheme()), dispatcher, allowFirstParty: true,
    });
    viewsIndex.registerWidgets(registry, widgetHost);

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
    const paramsSig = mkParams({
      view: 'views',
      tab: cfg.initialTab || 'dashboard',
      ...(cfg.initialViewId ? { view_id: cfg.initialViewId } : {}),
      ...(cfg.initialSection ? { section: cfg.initialSection } : {}),
    });
    const mkCtx = (paneId) => ({
      paneId,
      params: paramsSig,
      state,
      theme: reactive.signal(themeMod.resolveTheme()),
      signal: ac.signal,
      dispatch: async () => undefined,
    });

    const hub = viewsApi.acquireViewsHub(document, state, widgetHost, ac.signal);
    viewsCatalog.mountViewsCatalog(catHost, mkCtx('slot:views.catalog'), widgetHost);
    viewsHost.mountViewsHost(hostPane, mkCtx('slot:views.host'), widgetHost);

    wb.mountWorkbenchTopbar(topPane, {
      view: viewSig,
      slots: reactive.signal([]),
      viewActions: reactive.signal([]),
      navigateView: () => {},
      dispatcher,
      signal: ac.signal,
      sync: { state },
    });

    await state.ready;
    state.setActionsSettled(true);
    const wantPhase = cfg.startOffline ? 'offline' : 'live';
    for (let i = 0; i < 100 && state.sync.peek().phase !== wantPhase; i++) {
      await new Promise((r) => setTimeout(r, 10));
    }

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
        full: c.querySelector('.imp-wb-sync-label-full')?.textContent ?? '',
        compact: c.querySelector('.imp-wb-sync-label-compact')?.textContent ?? '',
      };
    };

    window.__h = {
      state, mem, httpTr, idb, cache, client, hub, widgetHost, paramsSig, ac,
      topPane, catHost, hostPane, chipInfo,
      resetCls: () => { cls = 0; },
      getCls: () => cls,
      dispose: () => {
        po.disconnect();
        ac.abort();
        httpTr.close();
        state.dispose();
      },
    };
    return { phase: state.sync.peek().phase, outboxCount: state.outbox.peek().length };
  })()`;

  it('1. frame-0 Pending (0 ms, CLS <= 0.01, 0px overflow) -> commit on healthy & high-latency writes across tiles, catalog, host & overlays at 1440x900 and 443x862', async () => {
    for (const [width, height, mobile] of [[1440, 900, false], [443, 862, true]] as const) {
      resetSim();
      errors.length = 0;
      await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      await navigateFresh();

      const boot = await evalJs<{ phase: string }>(mountHarnessJs({
        instanceId: `inst_sp3_vp_${width}`,
        user: 'alice',
        attemptTimeoutMs: 4_000,
        retryBaseMs: 50,
        initialTab: 'dashboard',
        initialViewId: 'vi_existing',
        initialSection: 'inspect',
      }));
      assert.equal(boot.phase, 'live');

      await waitUntil(() => evalJs<boolean>(`Boolean(
        document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_existing"]')
        && document.querySelector('#sp3-host [data-part="overlays-inspector"] [data-part="records-details"]')
      )`), `initial views hydration at ${width}x${height}`);

      // Add high-latency delay on next instance create and record save so we observe frame-0 Pending before server ack.
      sim.pathFaults.set('POST /api/views/instances', [{ kind: 'delay', ms: 350 }]);
      sim.pathFaults.set('POST /api/views/records', [{ kind: 'delay', ms: 300 }]);
      sim.pathFaults.set('POST /api/views/annotations', [{ kind: 'delay', ms: 250 }]);
      sim.pathFaults.set('POST /api/views/saved-filters', [{ kind: 'delay', ms: 250 }]);

      const res = await evalJs<Record<string, unknown>>(`(async () => {
        const h = window.__h;
        const { viewsDialogs } = window.__sp3;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        h.resetCls();
        const cls = h.hub.snapshot.peek().classes.find((c) => c.class.id === 'vc_ops-grid');

        // Place dashboard tile -> immediate 0 ms Pending on tile & topbar Sync chip.
        const created = await viewsDialogs.addDashboardInstance({
          doc: document, hub: h.hub, cls, workbenchId: 'default', signal: h.ac.signal,
        });
        const tile = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="' + created.instance.id + '"]');
        const tileBadge = tile?.querySelector('[data-part="commit-badge"]');
        const tileHeadH0 = tile?.querySelector('.vw-tile-head')?.getBoundingClientRect().height ?? 0;
        const f0Tile = {
          present: Boolean(tile),
          badgeText: tileBadge?.textContent?.trim() ?? '',
          badgeState: tileBadge?.dataset.commitState ?? '',
          badgeHidden: tileBadge ? tileBadge.hidden : null,
          chipFull: h.chipInfo()?.full ?? '',
          docOver: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };

        // Enqueue annotation, saved filter, and owned record -> frame-0 Pending badges in inspector + host header.
        const annOp = await h.hub.enqueueAnnotationSave({ class_id: 'vc_ops-grid', instance_id: 'vi_existing', target_id: 'task-1', note: 'Watch closely', starred: true });
        const sfOp = await h.hub.enqueueSavedFilterSave({ class_id: 'vc_ops-grid', instance_id: 'vi_existing', name: 'Hot', filters: { scope: 'hot' } });
        const recOp = await h.hub.enqueueRecordSave({ class_id: 'vc_ops-grid', collection: 'items', data: { title: 'Row 1' } });
        await new Promise((r) => requestAnimationFrame(r));
        const hostBadge = document.querySelector('#sp3-host header.vw-header [data-part="commit-badge"]');
        const hostHeadH0 = document.querySelector('#sp3-host header.vw-header')?.getBoundingClientRect().height ?? 0;
        const annLi = document.querySelector('#sp3-host [data-part="annotations-list"] [data-part="commit-badge"]');
        const sfBadge = document.querySelector('#sp3-host [data-part="saved-filters-list"] [data-part="commit-badge"]');
        const recBadge = document.querySelector('#sp3-host [data-part="records-list"] [data-part="commit-badge"]');
        const f0Overlays = {
          hostText: hostBadge?.textContent?.trim() ?? '',
          hostState: hostBadge?.dataset.commitState ?? '',
          annText: annLi?.textContent?.trim() ?? '',
          sfText: sfBadge?.textContent?.trim() ?? '',
          recText: recBadge?.textContent?.trim() ?? '',
        };

        // Switch to catalog tab briefly to confirm catalog row shows Pending before ack, then reset CLS
        // to measure Pending -> Committed badge clearing with zero layout shift.
        h.paramsSig.value = { ...h.paramsSig.peek(), tab: 'catalog' };
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const catRow = document.querySelector('#sp3-catalog .vw-row[data-class-id="vc_ops-grid"]');
        const catRowH0 = catRow?.getBoundingClientRect().height ?? 0;
        const catRowBadge = catRow?.querySelector('[data-part="commit-badge"]');
        const f0Cat = { text: catRowBadge?.textContent?.trim() ?? '', state: catRowBadge?.dataset.commitState ?? '' };
        h.resetCls();

        // Wait for all ops to commit cleanly.
        for (let i = 0; i < 200; i++) {
          if (h.state.outbox.peek().every((e) => e.status === 'acked')) break;
          await new Promise((r) => setTimeout(r, 20));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settledCatBadge = document.querySelector('#sp3-catalog .vw-row[data-class-id="vc_ops-grid"] [data-part="commit-badge"]');
        const settledHostBadge = document.querySelector('#sp3-host header.vw-header [data-part="commit-badge"]');
        const catRowH1 = document.querySelector('#sp3-catalog .vw-row[data-class-id="vc_ops-grid"]')?.getBoundingClientRect().height ?? 0;
        const hostHeadH1 = document.querySelector('#sp3-host header.vw-header')?.getBoundingClientRect().height ?? 0;
        return {
          f0Tile, f0Overlays, f0Cat,
          settledChip: h.chipInfo(),
          settledCatHidden: settledCatBadge ? settledCatBadge.hidden : true,
          settledHostHidden: settledHostBadge ? settledHostBadge.hidden : true,
          cls: h.getCls(),
          heightDrift: Math.max(Math.abs(catRowH1 - catRowH0), Math.abs(hostHeadH1 - hostHeadH0)),
          tileHeadH0,
          ops: [annOp?.clientOpId, sfOp?.clientOpId, recOp?.clientOpId],
        };
      })()`);

      const f0Tile = res['f0Tile'] as Record<string, unknown>;
      assert.equal(f0Tile['present'], true, `tile painted at 0 ms (${width}x${height})`);
      assert.equal(f0Tile['badgeText'], 'Pending');
      assert.equal(f0Tile['badgeState'], 'pending');
      assert.equal(f0Tile['badgeHidden'], false);
      assert.match(String(f0Tile['chipFull']), /pending/);
      assert.equal(f0Tile['docOver'], 0, `0px horizontal overflow at ${width}x${height}`);

      const f0Ov = res['f0Overlays'] as Record<string, unknown>;
      assert.equal(f0Ov['hostText'], 'Pending');
      assert.equal(f0Ov['annText'], 'Pending');
      assert.equal(f0Ov['sfText'], 'Pending');
      assert.equal(f0Ov['recText'], 'Pending');

      const f0Cat = res['f0Cat'] as Record<string, unknown>;
      assert.equal(f0Cat['text'], 'Pending');
      assert.equal(f0Cat['state'], 'pending');

      assert.equal(res['settledChip'], null, 'sync chip clears after commit');
      assert.equal(res['settledCatHidden'], true, 'catalog Pending badge clears on commit');
      assert.equal(res['settledHostHidden'], true, 'host Pending badge clears on commit');
      assert.ok(Number(res['cls']) <= 0.01, `CLS <= 0.01 (got ${res['cls']}) at ${width}x${height}`);
      assert.equal(res['heightDrift'], 0, `0px row/header height drift when Pending clears at ${width}x${height}`);
      assert.equal(sim.annotations.size, 1);
      assert.equal(sim.savedFilters.size, 1);
      assert.equal(sim.records.size, 1);
      assert.equal(errors.length, 0, `zero page/console errors: ${errors.join('; ')}`);
    }
  });

  it('2. stalled create + 3x coalesced resize -> blackhole timeout -> mid-flush Page.reload -> deterministic ID substitution + dropped-ack probeOp dedupe (0 dupes)', async () => {
    resetSim();
    errors.length = 0;
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await navigateFresh();

    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp3_stall',
      user: 'alice',
      attemptTimeoutMs: 280,
      retryBaseMs: 80,
      initialTab: 'dashboard',
    }));
    await waitUntil(() => evalJs<boolean>(`Boolean(document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_existing"]'))`), 'dashboard hydrated');

    // First create attempt black-holes (triggers attemptTimeoutMs -> Queued), second drops ack after server commit (triggers probeOp dedupe).
    sim.pathFaults.set('POST /api/views/instances', [{ kind: 'blackhole' }, { kind: 'drop-ack' }]);
    sim.pathFaults.set('POST /api/views/records', [{ kind: 'drop-ack' }]);

    const preReload = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { viewsDialogs } = window.__sp3;
      const cls = h.hub.snapshot.peek().classes.find((c) => c.class.id === 'vc_ops-grid');
      const created = await viewsDialogs.addDashboardInstance({
        doc: document, hub: h.hub, cls, workbenchId: 'default', signal: h.ac.signal,
      });
      const tid = created.instance.id;
      // 3 rapid resizes on the still-pending tile -> coalesced into 1 queued move depending on create.
      await h.hub.enqueueMove({ instance_id: tid, expected_version: 0, tier_deltas: { wide: { grid: { col_span: 2, row_span: 1 } } } }, 'Resize 1');
      await h.hub.enqueueMove({ instance_id: tid, expected_version: 0, tier_deltas: { wide: { grid: { col_span: 3, row_span: 1 } } } }, 'Resize 2');
      await h.hub.enqueueMove({ instance_id: tid, expected_version: 0, tier_deltas: { wide: { grid: { col_span: 4, row_span: 2 } } } }, 'Resize 3');

      const tile = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="' + tid + '"]');
      const f0Col = tile?.dataset.colSpan ?? '';
      const f0Row = tile?.dataset.rowSpan ?? '';
      const moveEntries = h.state.outbox.peek().filter((e) => e.action?.payload?.op === 'inst.move');

      // Wait for blackhole attemptTimeoutMs to expire and transition tile badge to Queued.
      for (let i = 0; i < 120; i++) {
        const b = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="' + tid + '"] [data-part="commit-badge"]');
        if (b?.dataset.commitState === 'queued') break;
        await new Promise((r) => setTimeout(r, 20));
      }
      const stalledState = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="' + tid + '"] [data-part="commit-badge"]')?.dataset.commitState ?? '';
      // Also enqueue a view-owned record that will drop-ack after server commit.
      const recOp = await h.hub.enqueueRecordSave({ class_id: 'vc_ops-grid', collection: 'items', data: { title: 'DropAck Row' } });
      const createOp = h.state.outbox.peek().find((e) => e.action?.payload?.op === 'inst.create')?.clientOpId ?? '';
      return { tid, f0Col, f0Row, moveCount: moveEntries.length, moveDeps: moveEntries[0]?.dependsOn ?? [], stalledState, createOp, recOpId: recOp?.clientOpId ?? '' };
    })()`);

    assert.equal(preReload['f0Col'], '4', 'tile immediately reflects final coalesced width');
    assert.equal(preReload['f0Row'], '2', 'tile immediately reflects final coalesced height');
    assert.equal(preReload['moveCount'], 1, '3 resizes coalesced into 1 queued move');
    assert.deepEqual(preReload['moveDeps'], [preReload['createOp']], 'move causally depends on pending create');
    assert.equal(preReload['stalledState'], 'queued', 'black-holed stall transitions Pending -> Queued');

    // Wait until the drop-ack create has actually committed on the server (ack hung), then reload mid-flush!
    const createOpId = String(preReload['createOp']);
    await waitUntil(() => sim.committedOps.has(createOpId), 'server committed create before reload');
    closeHung();

    // Real Page.reload!
    const prevNonce = await evalJs<string>('String(window.__sp3Nonce ?? "")');
    await send('Page.reload', {});
    await waitReady(prevNonce);

    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp3_stall',
      user: 'alice',
      attemptTimeoutMs: 2_000,
      retryBaseMs: 50,
      initialTab: 'dashboard',
    }));

    // Wait for all persisted ops to probe/substitute server ID and drain cleanly.
    await waitUntil(() => evalJs<boolean>(`
      window.__h.state.outbox.peek().every((e) => e.status === 'acked')
      && window.__h.hub.snapshot.peek().instances.some((r) => r.instance.id.startsWith('vi_srv_'))
    `), 'post-reload outbox drained with server ID');

    const post = await evalJs<Record<string, unknown>>(`(() => {
      const tiles = [...document.querySelectorAll('#sp3-catalog .vw-tile')];
      const srvTile = tiles.find((t) => (t.dataset.instanceId || '').startsWith('vi_srv_'));
      return {
        srvCount: tiles.filter((t) => (t.dataset.instanceId || '').startsWith('vi_srv_')).length,
        pendingCount: tiles.filter((t) => (t.dataset.instanceId || '').startsWith('vi_pending_')).length,
        colSpan: srvTile?.dataset.colSpan ?? '',
        rowSpan: srvTile?.dataset.rowSpan ?? '',
        badgeHidden: srvTile?.querySelector('[data-part="commit-badge"]')?.hidden ?? true,
      };
    })()`);

    assert.equal(post['srvCount'], 1, '0 duplicate created tiles across drop-ack + reload');
    assert.equal(post['pendingCount'], 0, 'temp ID replaced cleanly without lingering ghost tile');
    assert.equal(post['colSpan'], '4', 'coalesced resize applied to substituted server ID');
    assert.equal(post['rowSpan'], '2');
    assert.equal(post['badgeHidden'], true);
    assert.ok(sim.probes.includes(createOpId), 'probeOp checked committed create after reload');
    assert.equal(sim.records.size, 1, 'dropped-ack record deduped with 0 duplicates');
    assert.equal(sim.posts.filter((p) => p.path === '/api/views/records').length, 1, 'record POST sent only once');
    assert.ok(sim.order.some((x) => x.startsWith('inst.create:vi_srv_')) && sim.order.some((x) => x.startsWith('inst.move:vi_srv_')));
    assert.ok(
      sim.order.findIndex((x) => x.startsWith('inst.create:vi_srv_')) < sim.order.findIndex((x) => x.startsWith('inst.move:vi_srv_')),
      'create committed strictly before coalesced move',
    );
  });

  it('3. 409 CAS Needs review, offline -> reconnect drain, pre-send Undo, one-way/tainted gates & sign-out/store isolation', async () => {
    resetSim();
    errors.length = 0;
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 1, mobile: true });
    await navigateFresh();

    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp3_a',
      user: 'alice',
      attemptTimeoutMs: 2_000,
      retryBaseMs: 40,
      initialTab: 'dashboard',
    }));
    await waitUntil(() => evalJs<boolean>(`Boolean(document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_cas"]'))`), 'dashboard hydrated');

    // (a) 409 CAS conflict pauses in Needs review without overwriting server v5.
    const casRes = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const op = await h.hub.enqueueUpdate({ instance_id: 'vi_cas', expected_version: 1, title_override: 'Stale Local Edit' }, 'Update stale');
      for (let i = 0; i < 120; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === op.clientOpId);
        if (e?.status === 'conflict') break;
        await new Promise((r) => setTimeout(r, 20));
      }
      await new Promise((r) => requestAnimationFrame(r));
      const tile = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_cas"]');
      const b = tile?.querySelector('[data-part="commit-badge"]');
      const entry = h.state.outbox.peek().find((x) => x.clientOpId === op.clientOpId);
      const badgeText = b?.textContent?.trim() ?? '';
      const badgeState = b?.dataset.commitState ?? '';
      const titleText = tile?.querySelector('.vw-tile-title')?.textContent?.trim() ?? '';
      await h.state.resolveConflict(op.clientOpId, 'take-server');
      return {
        status: entry?.status,
        serverVersion: entry?.conflict?.serverVersion,
        badgeText,
        badgeState,
        titleText,
      };
    })()`);
    assert.equal(casRes['status'], 'conflict');
    assert.equal(casRes['serverVersion'], 5);
    assert.equal(casRes['badgeText'], 'Needs review');
    assert.equal(casRes['badgeState'], 'review');
    assert.equal(casRes['titleText'], 'Server v5', 'conflicted edit does not overwrite server title');
    assert.equal(((sim.instances.get('vi_cas')!['instance'] as Record<string, unknown>)['title_override']), 'Server v5');

    // (b) Hard-offline: pre-send Undo cancels with 0 POSTs; remaining queued write drains on reconnect;
    //     one-way class delete & staged widening fail closed (E_OFFLINE_ONE_WAY); tainted class fails (E_TAINT_BLOCKED).
    const postsBeforeOffline = sim.posts.length;
    await send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    const offRes = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      h.mem.setFaults({ offline: true });
      for (let i = 0; i < 60 && h.state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));

      // Pre-send Undo cancellation while offline -> 0 POSTs.
      const undoOp = await h.hub.enqueueRecordSave({ class_id: 'vc_ops-grid', collection: 'items', data: { title: 'Undo Me' } });
      const cancelled = await h.hub.cancelPendingOp(undoOp.clientOpId, true);

      // Keep one queued annotation offline -> shows Queued badge & offline chip count.
      const keepOp = await h.hub.enqueueAnnotationSave({ class_id: 'vc_ops-grid', instance_id: 'vi_existing', target_id: 't-off', note: 'Offline note', starred: true });
      await new Promise((r) => requestAnimationFrame(r));
      const chipFull = h.chipInfo()?.full ?? '';
      const annBadge = h.hub.commitBadgeFor(keepOp.action.payload.targetId);

      // Safety boundaries offline: one-way delete, staged approval, and Ring 3b/tainted write.
      let delCode = '', widenCode = '', taintCode = '';
      try { await h.hub.api.deleteClass({ class_id: 'vc_ops-grid', plan_hash: 'p1' }, h.ac.signal); } catch (e) { delCode = e?.code || String(e); }
      try { await h.hub.api.approveStagedClass({ class_id: 'vc_staged-view', staged_version: 2 }, h.ac.signal); } catch (e) { widenCode = e?.code || String(e); }
      try { await h.hub.enqueueRecordSave({ class_id: 'vc_repo-tainted', collection: 'items', data: { title: 'Nope' } }); } catch (e) { taintCode = e?.code || String(e); }
      return { cancelled, chipFull, annState: annBadge?.state, annLabel: annBadge?.label, delCode, widenCode, taintCode };
    })()`);

    assert.equal(offRes['cancelled'], true);
    assert.match(String(offRes['chipFull']), /1 queued/);
    assert.equal(offRes['annState'], 'queued');
    assert.equal(offRes['annLabel'], 'Queued');
    assert.equal(offRes['delCode'], 'E_OFFLINE_ONE_WAY');
    assert.equal(offRes['widenCode'], 'E_OFFLINE_ONE_WAY');
    assert.equal(offRes['taintCode'], 'E_TAINT_BLOCKED');
    assert.equal(sim.posts.length, postsBeforeOffline, '0 POSTs emitted while offline (including cancelled Undo & blocked one-way/tainted)');

    // Reconnect and verify only the kept offline annotation drains (cancelled Undo never sent).
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await evalJs(`window.__h.mem.clearFaults(); window.dispatchEvent(new Event('online'));`);
    await waitUntil(() => evalJs<boolean>(`window.__h.state.sync.peek().phase === 'live' && window.__h.state.outbox.peek().every((e) => e.status === 'acked')`), 'offline annotation drained on reconnect');
    assert.equal(sim.annotations.size, 1);
    assert.equal(sim.records.size, 0, 'pre-send Undo record never posted to server');

    // (c) Sign-out, principal, and store isolation.
    const iso = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const { idbMod, swMod, wb } = window.__sp3;
      const alice = wb.computePrincipalHash('alice', true);
      const bob = wb.computePrincipalHash('bob', true);
      h.mem.setFaults({ offline: true });
      for (let i = 0; i < 60 && h.state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));
      await h.hub.enqueueRecordSave({ class_id: 'vc_ops-grid', collection: 'items', data: { title: 'Alice Private' } });

      const dbBob = idbMod.createIdbStorage({ instanceId: 'inst_sp3_a', principalHash: bob, storeId: 'default' });
      const dbStore2 = idbMod.createIdbStorage({ instanceId: 'inst_sp3_a', principalHash: alice, storeId: 'store-2' });
      const dbSib = idbMod.createIdbStorage({ instanceId: 'inst_sp3_b', principalHash: alice, storeId: 'default' });
      const bobCount = (await dbBob.load()).outbox.length;
      const store2Count = (await dbStore2.load()).outbox.length;
      await dbSib.saveLocal('keep', 'yes');
      dbBob.close(); dbStore2.close(); dbSib.close();

      await caches.open(swMod.versionCacheName('v1', 'inst_sp3_a'));
      await caches.open(swMod.versionCacheName('v1', 'inst_sp3_b'));
      h.dispose();
      delete window.__h;

      await wb.performInstanceSignOut({
        instanceId: 'inst_sp3_a',
        basePath: '',
        unregisterSw: false,
        logoutFetch: (sig) => fetch('/api/auth/logout?mode=sp3', { method: 'POST', signal: sig }),
        waitForLogout: true,
      });
      const dbs = (await indexedDB.databases()).map((d) => d.name || '');
      const cks = await caches.keys();
      return {
        bobCount, store2Count,
        hasADb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp3_a:')),
        hasBDb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp3_b:')),
        hasACache: cks.some((k) => k.startsWith('imp-sw-v2:inst_sp3_a:')),
        hasBCache: cks.includes(swMod.versionCacheName('v1', 'inst_sp3_b')),
      };
    })()`);
    assert.equal(iso['bobCount'], 0, 'sibling principal isolated from alice outbox');
    assert.equal(iso['store2Count'], 0, 'sibling store isolated from default outbox');
    assert.equal(iso['hasADb'], false, 'sign-out wipes inst_sp3_a IDB');
    assert.equal(iso['hasBDb'], true, 'sign-out spares sibling instance IDB');
    assert.equal(iso['hasACache'], false);
    assert.equal(iso['hasBCache'], true);
    assert.equal(errors.length, 0, `zero page/console errors: ${errors.join('; ')}`);
  });

  it('4. 409 E_OP_UNKNOWN + probeOp unknown -> Needs review, dropped-ack overlay UI visibility & post-commit Inspector Undo', async () => {
    resetSim();
    errors.length = 0;
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await navigateFresh();

    await evalJs(mountHarnessJs({
      instanceId: 'inst_sp3_r2',
      user: 'alice',
      attemptTimeoutMs: 260,
      retryBaseMs: 40,
      initialTab: 'dashboard',
      initialViewId: 'vi_existing',
      initialSection: 'inspect',
    }));
    await waitUntil(() => evalJs<boolean>(`Boolean(
      document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_cas"]')
      && document.querySelector('#sp3-host [data-part="overlays-inspector"] [data-part="records-details"]')
    )`), 'dashboard & inspector hydrated');

    // (a) 409 E_OP_UNKNOWN + probeOp status: 'unknown' stays in 'unknown' (not 'conflict') with Needs review badge.
    sim.pathFaults.set('POST /api/views/instances/vi_cas', [{ kind: '409-unknown' }]);
    const unkRes = await evalJs<Record<string, unknown>>(`(async () => {
      const h = window.__h;
      const op = await h.hub.enqueueUpdate({ instance_id: 'vi_cas', expected_version: 5, title_override: 'Unknown Edit' }, 'Unknown edit');
      for (let i = 0; i < 120; i++) {
        const e = h.state.outbox.peek().find((x) => x.clientOpId === op.clientOpId);
        if (e?.status === 'unknown' || e?.status === 'conflict') break;
        await new Promise((r) => setTimeout(r, 20));
      }
      await new Promise((r) => setTimeout(r, 80));
      await new Promise((r) => requestAnimationFrame(r));
      const entry = h.state.outbox.peek().find((x) => x.clientOpId === op.clientOpId);
      const b = document.querySelector('#sp3-catalog .vw-tile[data-instance-id="vi_cas"] [data-part="commit-badge"]');
      const out = {
        opId: op.clientOpId,
        status: entry?.status,
        hasConflict: Boolean(entry?.conflict),
        badgeText: b?.textContent?.trim() ?? '',
        badgeState: b?.dataset.commitState ?? '',
        badgeTone: b?.getAttribute('tone') ?? '',
      };
      h.state.dismissOp(op.clientOpId);
      return out;
    })()`);
    assert.equal(unkRes['status'], 'unknown', '409 E_OP_UNKNOWN must stay unknown, not conflict');
    assert.equal(unkRes['hasConflict'], false);
    assert.equal(unkRes['badgeText'], 'Needs review');
    assert.equal(unkRes['badgeState'], 'review');
    assert.equal(unkRes['badgeTone'], 'warn');
    assert.ok(sim.probes.includes(String(unkRes['opId'])), 'probeOp ran for 409 E_OP_UNKNOWN');

    // (b) Dropped-ack ann/sf/rec saves stay visible in the live Inspector UI (both acked & immediate retirement r >= ackSeq).
    for (const [label, probeSeq] of [['acked', null], ['retired', 0]] as const) {
      sim.forceProbeSeq = probeSeq;
      sim.pathFaults.set('POST /api/views/annotations', [{ kind: 'drop-ack' }]);
      sim.pathFaults.set('POST /api/views/saved-filters', [{ kind: 'drop-ack' }]);
      sim.pathFaults.set('POST /api/views/records', [{ kind: 'drop-ack' }]);
      const opIds = await evalJs<string[]>(`(async () => {
        const h = window.__h;
        const a = await h.hub.enqueueAnnotationSave({ class_id: 'vc_ops-grid', instance_id: 'vi_existing', target_id: 't-${label}', note: 'Note ${label}', starred: true, labels: ['vip'] });
        const s = await h.hub.enqueueSavedFilterSave({ class_id: 'vc_ops-grid', instance_id: 'vi_existing', name: 'Filter ${label}', filters: { scope: '${label}' }, param_values: { scope: '${label}' }, pinned: true });
        const r = await h.hub.enqueueRecordSave({ class_id: 'vc_ops-grid', collection: 'items', data: { title: 'Rec ${label}' } });
        return [a.clientOpId, s.clientOpId, r.clientOpId];
      })()`);
      await waitUntil(() => evalJs<boolean>(`(() => {
        const ids = ${JSON.stringify(opIds)};
        const ob = window.__h.state.outbox.peek();
        return ids.every((id) => {
          const e = ob.find((x) => x.clientOpId === id);
          return ${probeSeq === 0 ? '!e' : '!e || e.status === "acked"'};
        });
      })()`), `dropped-ack overlays settled (${label})`);
      closeHung();
      await waitUntil(() => evalJs<boolean>(`(() => {
        const h = document.querySelector('#sp3-host [data-part="overlays-inspector"]');
        if (!h) return false;
        const ann = h.querySelector('[data-part="annotations-list"]')?.textContent ?? '';
        const sf = h.querySelector('[data-part="saved-filters-list"]')?.textContent ?? '';
        const rec = h.querySelector('[data-part="records-list"]')?.textContent ?? '';
        const badges = h.querySelectorAll('[data-part="commit-badge"]:not([hidden])').length;
        return ann.includes('t-${label}') && sf.includes('Filter ${label}') && rec.includes('Rec ${label}') && badges === 0;
      })()`), `dropped-ack overlays remain visible in Inspector UI (${label})`);
      for (const id of opIds) {
        assert.equal(sim.posts.filter((p) => p.opId === id).length, 1, `0 duplicate POST for ${id}`);
      }
    }
    sim.forceProbeSeq = null;

    // (c) Post-commit Undo on Inspector save & delete for saved filters, annotations, and records.
    const clickToastUndo = async (msgPrefix: string) => {
      await waitUntil(() => evalJs<boolean>(`(() => {
        const ts = [...document.querySelectorAll('imp-toast')];
        return ts.some((t) => (t.getAttribute('message') || '').startsWith(${JSON.stringify(msgPrefix)})
          && !t.querySelector('button[data-kind="undo"]')?.hidden);
      })()`), `settled toast with Undo: ${msgPrefix}`);
      await evalJs(`(() => {
        const ts = [...document.querySelectorAll('imp-toast')];
        const t = ts.find((x) => (x.getAttribute('message') || '').startsWith(${JSON.stringify(msgPrefix)})
          && !x.querySelector('button[data-kind="undo"]')?.hidden);
        t.querySelector('button[data-kind="undo"]').click();
      })()`);
    };
    const waitDrained = (label: string) =>
      waitUntil(() => evalJs<boolean>(`window.__h.state.outbox.peek().every((e) => e.status === 'acked')`), label);

    // Save -> commit -> Undo (enqueues causal delete) for sf, ann, rec.
    const saveCases = [
      {
        label: 'sf.save',
        setup: `
          document.querySelector('#sp3-host [data-part="saved-filter-name"]').value = 'UndoSF';
          document.querySelector('#sp3-host [data-action="save-filter-preset"]').dispatchEvent(new CustomEvent('imp-action'));
        `,
        toast: 'Saved "UndoSF"',
        exists: () => [...sim.savedFilters.values()].some((x) => (x['saved_filter'] as Record<string, unknown>)['name'] === 'UndoSF'),
        listSel: '[data-part="saved-filters-list"]',
        needle: 'UndoSF',
      },
      {
        label: 'ann.save',
        setup: `
          document.querySelector('#sp3-host [data-part="annotation-target"]').value = 't-undo';
          document.querySelector('#sp3-host [data-part="annotation-note"]').value = 'Undo note';
          document.querySelector('#sp3-host [data-action="save-annotation"]').dispatchEvent(new CustomEvent('imp-action'));
        `,
        toast: 'Annotation saved',
        exists: () => [...sim.annotations.values()].some((x) => (x['annotation'] as Record<string, unknown>)['target_id'] === 't-undo'),
        listSel: '[data-part="annotations-list"]',
        needle: 't-undo',
      },
      {
        label: 'rec.save',
        setup: `
          document.querySelector('#sp3-host [data-part="record-data"]').value = '{"title":"UndoRec"}';
          document.querySelector('#sp3-host [data-action="save-record"]').dispatchEvent(new CustomEvent('imp-action'));
        `,
        toast: 'Record saved',
        exists: () => [...sim.records.values()].some((x) => ((x['record'] as Record<string, unknown>)['data'] as Record<string, unknown>)['title'] === 'UndoRec'),
        listSel: '[data-part="records-list"]',
        needle: 'UndoRec',
      },
    ];
    for (const tc of saveCases) {
      await evalJs(`document.querySelectorAll('imp-toast').forEach((t) => t.dismiss?.()); ${tc.setup}`);
      await waitUntil(tc.exists, `${tc.label} committed on server`);
      await waitDrained(`${tc.label} acked`);
      await clickToastUndo(tc.toast);
      await waitUntil(() => !tc.exists(), `${tc.label} post-commit Undo deleted on server`);
      await waitDrained(`${tc.label} undo drained`);
      const text = await evalJs<string>(`document.querySelector('#sp3-host ${tc.listSel}')?.textContent ?? ''`);
      assert.ok(!text.includes(tc.needle), `${tc.label} removed from Inspector UI after Undo`);
    }

    // Delete -> commit -> Undo (enqueues causal restore save preserving payload) for sf, ann, rec.
    const sfId = [...sim.savedFilters.entries()].find(([, v]) => (v['saved_filter'] as Record<string, unknown>)['name'] === 'Filter acked')![0];
    const annId = [...sim.annotations.entries()].find(([, v]) => (v['annotation'] as Record<string, unknown>)['target_id'] === 't-acked')![0];
    const recId = [...sim.records.entries()].find(([, v]) => ((v['record'] as Record<string, unknown>)['data'] as Record<string, unknown>)['title'] === 'Rec acked')![0];
    const delCases = [
      { label: 'sf.delete', action: `delete-saved-filter-${sfId}`, toast: 'Removed "Filter acked"', has: () => sim.savedFilters.has(sfId), listSel: '[data-part="saved-filters-list"]', needle: 'Filter acked' },
      { label: 'ann.delete', action: `delete-annotation-${annId}`, toast: 'Removed annotation', has: () => sim.annotations.has(annId), listSel: '[data-part="annotations-list"]', needle: 't-acked' },
      { label: 'rec.delete', action: `delete-record-${recId}`, toast: 'Removed record', has: () => sim.records.has(recId), listSel: '[data-part="records-list"]', needle: 'Rec acked' },
    ];
    for (const tc of delCases) {
      await evalJs(`
        document.querySelectorAll('imp-toast').forEach((t) => t.dismiss?.());
        document.querySelector('#sp3-host [data-action="${tc.action}"]').dispatchEvent(new CustomEvent('imp-action'));
      `);
      await waitUntil(() => !tc.has(), `${tc.label} committed on server`);
      await waitDrained(`${tc.label} acked`);
      await clickToastUndo(tc.toast);
      await waitUntil(tc.has, `${tc.label} post-commit Undo restored on server`);
      await waitDrained(`${tc.label} undo drained`);
      const text = await evalJs<string>(`document.querySelector('#sp3-host ${tc.listSel}')?.textContent ?? ''`);
      assert.ok(text.includes(tc.needle), `${tc.label} restored in Inspector UI after Undo`);
    }
    const restoredSf = sim.savedFilters.get(sfId)!['saved_filter'] as Record<string, unknown>;
    assert.deepEqual(restoredSf['filters'], { scope: 'acked' });
    assert.deepEqual(restoredSf['param_values'], { scope: 'acked' });
    assert.equal(restoredSf['pinned'], true);
    const restoredAnn = sim.annotations.get(annId)!['annotation'] as Record<string, unknown>;
    assert.equal(restoredAnn['note'], 'Note acked');
    assert.equal(restoredAnn['starred'], true);
    assert.deepEqual(restoredAnn['labels'], ['vip']);
    const restoredRec = sim.records.get(recId)!['record'] as Record<string, unknown>;
    assert.equal(restoredRec['collection'], 'items');
    assert.deepEqual(restoredRec['data'], { title: 'Rec acked' });
    assert.equal(errors.length, 0, `zero page/console errors: ${errors.join('; ')}`);
  });
});
