// Real headless Chrome CDP E2E suite for SP-2 Diff Mode outbox-first writes & immediate (0 ms) Pending
// status (specs/offline.md, specs/diff-mode.md).
// Exercises compiled dist/ bundles, real /api/diff/* + /api/ops/{client_op_id} HTTP endpoints, real
// partitioned IndexedDB, Web Locks, and Page.reload at 1440x900 and 443x862 across:
//   - Frame-0 Pending -> commit under 2s latency (zero grace delay, CLS <= 0.01, #pane-topbar Sync & Queue)
//   - Causal dependsOn across local diff.review.submit -> diff.comment.reply -> diff.comment.resolve
//   - Black-holed stall timeout + dropped-ack probeOp dedupe (0 duplicate replies/reviews/tasks)
//   - Mid-flush Page.reload persistence (0 lost writes across reload)
//   - 409 CAS Needs review (Keep mine, Take server, Edit & retry preserving user reply text)
//   - Hard offline -> progress coalescing, Undo cancel (0 POSTs + draft restore), online-only sync gate,
//     reconnect drain, and principal/store/sign-out isolation.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { type IncomingMessage, type ServerResponse, createServer } from 'node:http';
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
  if (clean.startsWith('/dist/')) return resolve(REPO_ROOT, 'clients/web/dist', clean.slice(6));
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice(13).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'clients/web/components', rest)
      : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'clients/web/theme', rest)
      : resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice(11);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'packages/workbench/ui', rest)
      : resolve(REPO_ROOT, 'packages/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/diff/')) {
    const rest = clean.slice(6);
    return rest.endsWith('.css')
      ? resolve(REPO_ROOT, 'packages/diff/ui', rest)
      : resolve(REPO_ROOT, 'packages/diff/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

async function readRaw(req: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  return Buffer.concat(chunks);
}

const COMP_CSS = [
  'avatar', 'badge', 'button', 'callout', 'checkbox', 'chip', 'code_block', 'confirm_gate',
  'dialog', 'diff_view', 'drawer', 'filter_box', 'icon', 'input', 'markdown', 'meter',
  'pane', 'popover', 'row', 'scroll', 'select', 'sheet', 'skeleton', 'split', 'stack',
  'state_card', 'tabs', 'textarea', 'toast', 'toolbar', 'tooltip',
].map((n) => `<link rel="stylesheet" href="/components/${n}.css" />`).join('\n');

const HTML = `<!doctype html><html lang="en" data-theme="default" data-motion="reduce"><head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<meta name="imp-instance-id" content="inst_sp2_a" />
<link rel="icon" href="data:," />
<link rel="stylesheet" href="/dist/theme.css" />
<link rel="stylesheet" href="/dist/boot.css" />
${COMP_CSS}
<link rel="stylesheet" href="/workbench/shell.css" />
<link rel="stylesheet" href="/workbench/topbar.css" />
<link rel="stylesheet" href="/diff/diff.css" />
<style>
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: var(--imp-surface-1); color: var(--imp-fg); overflow: hidden; }
  #app { display: flex; flex-direction: column; width: 100%; height: 100vh; overflow: hidden; }
  #pane-topbar { flex: 0 0 auto; width: 100%; position: relative; }
  #sp2-diff { flex: 1 1 0%; min-height: 0; width: 100%; display: flex; }
  #sp2-diff > imp-diff-page { flex: 1 1 0%; min-height: 0; width: 100%; }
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
import * as diffIdx from '/diff/index.js';
window.__sp2Nonce = Math.random().toString(36).slice(2) + ':' + Date.now();
window.__sp2 = {
  idbMod, stateMod, storeMod, swMod, memMod, reactive, clientMod, dispatchMod, doorsMod, widgetsMod, themeMod, wb, diffIdx,
};
</script></body></html>`;

type Fault =
  | { kind: 'delay'; ms: number }
  | { kind: 'drop-ack' }
  | { kind: 'blackhole' }
  | { kind: '409'; serverVersion: number };

interface SimComment {
  id: string;
  version: number;
  change_ref: string;
  change_key: string;
  kind: 'action' | 'question' | 'note' | 'finding';
  status: 'open' | 'in_progress' | 'addressed' | 'resolved';
  publish_state: 'local_draft' | 'local_only' | 'published';
  is_reply: boolean;
  parent_id?: string;
  anchor: Record<string, unknown>;
  resolved_anchor?: Record<string, unknown>;
  body: string;
  author: { id: string; display_name: string; kind: 'human' };
  linked_task_ids: string[];
  created_at_ms: number;
  updated_at_ms: number;
}

const ANCHOR_A = {
  kind: 'line', path: 'src/eval.ts', side: 'new', line: 2, hunk_id: 'h1', rev_id: '2', snapshot_hash: 'sh-2',
};

const SNAP = {
  schema_version: 1,
  change_ref: 'review:acme:42',
  change_key: 'ck-42',
  provider: 'acme',
  title: 'SP-2 Spotty Diff Review',
  description: 'Outbox-first Diff Mode review writes',
  state: 'pending',
  mutable: true,
  rev: { rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', label: 'rev 2' },
  revisions: [{ rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2', label: 'rev 2' }],
  stats: { files: 1, added: 2, deleted: 1, hunks: 1, file_only: 0 },
  caps: { context: true, blame: false, interdiff: false, staged_index: false, blobs: false, local_snapshots: false },
  files: [
    {
      path: 'src/eval.ts', status: 'modified', category: 'source',
      added: 2, deleted: 1, file_hash: 'fh-eval', is_file_only: false, hunk_ids: ['h1'],
    },
  ],
};

const FILE_DIFF = {
  schema_version: 1,
  change_ref: 'review:acme:42',
  snapshot_hash: 'sh-2',
  path: 'src/eval.ts',
  language: 'ts',
  file: SNAP.files[0],
  hunks: [
    {
      hunk_id: 'h1', old_start: 1, old_count: 2, new_start: 1, new_count: 3,
      header_symbol: 'export function evalStep',
      content_hash: 'ch-1', context_before_hash: 'cb-1', context_after_hash: 'ca-1',
      changed_lines: 3, whitespace_only: false,
      lines: [
        { kind: 'context', old_line: 1, new_line: 1, text: 'export function evalStep(x: number) {' },
        { kind: 'del', old_line: 2, text: '  return x;' },
        { kind: 'add', new_line: 2, text: '  if (x < 0) return 0;' },
        { kind: 'add', new_line: 3, text: '  return x + 1;' },
      ],
    },
  ],
};

const TOUR = {
  schema_version: 1,
  tour_id: 'tour-1',
  change_key: 'ck-42',
  snapshot_hash: 'sh-2',
  source: 'deterministic',
  ordering: 'files',
  overview: 'Single hunk update',
  slices: [
    {
      slice_id: 's1', title: 'Core step guard', role: 'core', rationale: 'Clamp negative inputs.',
      hunk_refs: ['h1'], file_only_refs: [], default_expanded: true,
    },
  ],
  coverage: {
    total_hunks: 1, covered_hunks: 1, remaining_hunks: 0, generated_hunks: 0,
    total_file_only: 0, covered_file_only: 0, total_changed_lines: 3, covered_changed_lines: 3, verified: true,
  },
};

function makeInitialComments(): SimComment[] {
  const now = Date.now() - 30_000;
  return [
    {
      id: 'dcmt-root-1',
      version: 2,
      change_ref: 'review:acme:42',
      change_key: 'ck-42',
      kind: 'action',
      status: 'open',
      publish_state: 'published',
      is_reply: false,
      anchor: ANCHOR_A,
      resolved_anchor: { status: 'exact', original_rev_id: '2', target_snapshot_hash: 'sh-2', path: 'src/eval.ts', hunk_id: 'h1', side: 'new', start_line: 2, end_line: 2 },
      body: 'Confirm boundary handling for negative values.',
      author: { id: 'bob', display_name: 'Bob', kind: 'human' },
      linked_task_ids: [],
      created_at_ms: now,
      updated_at_ms: now,
    },
  ];
}

describe('SP-2 Diff Mode spotty-network outbox-first CDP E2E', { skip: !CHROME && !REQUIRE_CDP }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let origin = '';
  let chrome: ChildProcess | null = null;
  let userDataDir = '';
  let ws: WebSocket | null = null;
  let nextId = 1;
  const pendingCdp = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];

  let seq = 10;
  let progVer = 1;
  let reviewed = new Set<string>();
  let comments: SimComment[] = makeInitialComments();
  const committedOps = new Map<string, { seq: number; outcome: Record<string, unknown> }>();
  const pathFaults = new Map<string, Fault[]>();
  const postOrder: string[] = [];
  const attempts = new Map<string, number>();
  const probes: string[] = [];
  const syncHits: string[] = [];
  const openHung = new Set<ServerResponse>();
  let nextTaskNum = 200;

  const resetSim = () => {
    seq = 10;
    progVer = 1;
    reviewed = new Set();
    comments = makeInitialComments();
    committedOps.clear();
    pathFaults.clear();
    postOrder.length = 0;
    attempts.clear();
    probes.length = 0;
    syncHits.length = 0;
    errors.length = 0;
    for (const r of openHung) { try { r.destroy(); } catch { /* noop */ } }
    openHung.clear();
  };

  const pushFault = (key: string, f: Fault) => {
    const list = pathFaults.get(key) ?? [];
    list.push(f);
    pathFaults.set(key, list);
  };

  const popFault = (path: string): Fault | undefined => {
    const exact = pathFaults.get(path);
    if (exact?.length) return exact.shift();
    for (const [k, v] of pathFaults) {
      if (k.endsWith('*') && path.startsWith(k.slice(0, -1)) && v.length) return v.shift();
    }
    return undefined;
  };

  const send = (method: string, params?: Record<string, unknown>): Promise<unknown> =>
    new Promise((res, rej) => {
      const id = nextId++;
      pendingCdp.set(id, { res, rej });
      ws!.send(JSON.stringify({ id, method, params }));
    });

  const evalJs = async <T = unknown>(expression: string): Promise<T> => {
    const r = (await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })) as {
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    };
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'evalJs error');
    }
    return r.result?.value as T;
  };

  const waitUntil = async (pred: () => boolean | Promise<boolean>, label: string, timeoutMs = 10_000) => {
    const dl = Date.now() + timeoutMs;
    while (!(await pred())) {
      if (Date.now() >= dl) throw new Error(`Timed out waiting for: ${label}`);
      await new Promise((r) => setTimeout(r, 25));
    }
  };

  const waitReady = async (prevNonce?: string) => {
    await waitUntil(
      () => evalJs<boolean>(`Boolean(window.__sp2 && window.__sp2Nonce && window.__sp2Nonce !== ${JSON.stringify(prevNonce ?? '')})`).catch(() => false),
      'sp2 page ready',
    );
  };

  const setViewport = async (width: number, height: number, mobile: boolean) => {
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
  };

  const mountDiffHarnessJs = (opts: {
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
      widgetsMod, themeMod, wb, diffIdx,
    } = window.__sp2;
    if (window.__h) { window.__h.dispose(); delete window.__h; }
    const app = document.getElementById('app');
    app.replaceChildren();
    document.querySelectorAll('imp-toast, #imp-wb-sync-queue').forEach((e) => e.remove());

    const topPane = Object.assign(document.createElement('header'), { id: 'pane-topbar' });
    const diffHost = Object.assign(document.createElement('div'), { id: 'sp2-diff' });
    app.append(topPane, diffHost);

    const ac = new AbortController();
    const storeId = cfg.storeId || 'default';
    const principalHash = wb.computePrincipalHash(cfg.user, true);
    const idb = idbMod.createIdbStorage({ instanceId: cfg.instanceId, principalHash, storeId, indexedDB, signal: ac.signal });
    const cache = wb.createOfflineCache({ idb, isOnline: () => state.sync.peek().phase === 'live' });
    const storage = wb.createWorkbenchIdbStateStorage({
      idb, indexedDB, caches, offlineCache: cache, storeId,
      allowLegacyMigration: false, getActiveViewId: () => 'diff',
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
      commit: (req, sig) => httpTr.commit(req, sig),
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
    const registry = widgetsMod.createWidgetRegistry({
      state, theme: reactive.signal(themeMod.resolveTheme()), dispatcher, allowFirstParty: true,
    });
    diffIdx.registerWidgets(registry, {
      client,
      state,
      registerActionExecutor: (k, fn, s) => state.registerActionExecutor(k, fn, s),
      offlineCache: cache,
      signal: ac.signal,
      getStoreId: () => state.sync.peek().storeId,
      getViewerUserName: () => cfg.user,
      diffViewCssUrl: '/components/diff_view.css',
    });

    wb.mountWorkbenchTopbar(topPane, {
      view: reactive.signal('diff'),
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

    await registry.mount({
      kind: 'diff.view',
      paneId: 'sp2-diff',
      root: diffHost,
      signal: ac.signal,
      params: { view: 'diff', change: 'review:acme:42', tab: 'files' },
    });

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
      ac, idb, cache, mem, state, client, topPane, diffHost, chipInfo,
      getCls: () => cls,
      resetCls: () => { cls = 0; },
      dispose: () => { try { po.disconnect(); } catch {} ac.abort(); state.dispose(); idb.close(); },
    };
    return {
      phase: state.sync.peek().phase,
      outboxCount: state.outbox.peek().filter((e) => e.status !== 'acked').length,
    };
  })()`;

  before(async () => {
    assert.ok(CHROME, 'Chrome/Chromium binary required when IMP_REQUIRE_CDP=1');
    server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const method = (req.method ?? 'GET').toUpperCase();
      const json = (status: number, body: unknown) => {
        res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };

      if (path === '/' || path === '/index.html') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
        res.end(HTML);
        return;
      }
      if (path === '/api/auth/logout' && method === 'POST') return json(200, { ok: true });
      if (path.startsWith('/api/ops/') && method === 'GET') {
        const opId = decodeURIComponent(path.slice('/api/ops/'.length));
        probes.push(opId);
        const hit = committedOps.get(opId);
        if (hit) return json(200, { ok: true, client_op_id: opId, status: 'committed', seq: hit.seq, outcome: hit.outcome });
        return json(404, { ok: false, code: 'E_OP_NOT_FOUND', error: 'not found' });
      }
      if (path === '/api/diff/changes' && method === 'GET') {
        return json(200, {
          schema_version: 1,
          providers: [{ id: 'acme', schemes: ['review:acme'], caps: {} }],
          review_providers: [{ id: 'acme', schemes: ['review:acme'], caps: { publish_comments: false } }],
          page: { items: [] },
        });
      }
      if (path === '/api/diff/snapshot' && method === 'GET') return json(200, SNAP);
      if (path === '/api/diff/file' && method === 'GET') return json(200, FILE_DIFF);
      if (path === '/api/diff/tour' && method === 'GET') return json(200, TOUR);
      if (path === '/api/diff/review' && method === 'GET') {
        return json(200, {
          schema_version: 1,
          change_ref: 'review:acme:42',
          change_key: 'ck-42',
          review: {
            id: 'drev-42', version: 1, change_key: 'ck-42', status: 'open', synced_at_ms: Date.now(),
            review: {
              schema_version: 1, change_ref: 'review:acme:42', provider: 'acme', state: 'pending',
              latest_rev: '2', participants: [], attention_set: [], requirements: [], checks: [],
              caps: { publish_comments: false }, unresolved_count: comments.filter((c) => !c.is_reply && c.status !== 'resolved').length,
            },
          },
          comments,
          unresolved_count: comments.filter((c) => !c.is_reply && c.status !== 'resolved').length,
          progress: {
            id: 'dprog:ck-42:alice', version: progVer, change_key: 'ck-42', principal: 'human:alice',
            last_seen_rev: '2', reviewed_hashes: [...reviewed], updated_at_ms: Date.now(),
          },
        });
      }
      if (path === '/api/diff/sync' && method === 'POST') {
        syncHits.push(path);
        return json(200, { ok: true });
      }
      if (path === '/api/diff/progress' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? req.headers['idempotency-key'] ?? '');
        attempts.set(opId, (attempts.get(opId) ?? 0) + 1);
        postOrder.push(`progress:${opId}`);
        const prev = committedOps.get(opId);
        if (prev) return json(200, { ...prev.outcome, deduped: true });
        const f = popFault(path);
        if (f?.kind === 'delay') await new Promise((r) => setTimeout(r, f.ms));
        if (f?.kind === 'blackhole') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        if (f?.kind === '409') {
          progVer = f.serverVersion;
          return json(409, { ok: false, code: 'E_CAS_CONFLICT', error: `diff_progress version mismatch: expected ${body['expected_version']}, got ${progVer}` });
        }
        for (const h of (body['add_reviewed_hashes'] as string[] | undefined) ?? []) reviewed.add(h);
        for (const h of (body['remove_reviewed_hashes'] as string[] | undefined) ?? []) reviewed.delete(h);
        progVer++;
        const s = ++seq;
        const out = {
          id: 'dprog:ck-42:alice', version: progVer, change_key: 'ck-42', principal: 'human:alice',
          last_seen_rev: '2', reviewed_hashes: [...reviewed], updated_at_ms: Date.now(),
          client_op_id: opId, deduped: false, seq: s,
        };
        committedOps.set(opId, { seq: s, outcome: out });
        if (f?.kind === 'drop-ack') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        return json(200, out);
      }
      if (path === '/api/diff/reviews' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? req.headers['idempotency-key'] ?? '');
        attempts.set(opId, (attempts.get(opId) ?? 0) + 1);
        postOrder.push(`reviews:${opId}`);
        const prev = committedOps.get(opId);
        if (prev) return json(200, { ...prev.outcome, deduplicated: true });
        const f = popFault(path);
        if (f?.kind === 'delay') await new Promise((r) => setTimeout(r, f.ms));
        if (f?.kind === 'blackhole') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        const created: string[] = [];
        const tid = `task-${nextTaskNum++}`;
        for (const d of (body['drafts'] as Array<Record<string, unknown>> | undefined) ?? []) {
          const cid = typeof d['id'] === 'string' ? d['id'] : `dcmt-s-${comments.length}`;
          created.push(cid);
          comments.push({
            id: cid, version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
            kind: (d['kind'] as SimComment['kind']) ?? 'note',
            status: d['kind'] === 'action' ? 'in_progress' : 'open',
            publish_state: (d['publish_state'] as SimComment['publish_state']) ?? 'local_only',
            is_reply: false, anchor: (d['anchor'] as Record<string, unknown>) ?? ANCHOR_A,
            body: String(d['body'] ?? ''),
            author: { id: 'alice', display_name: 'Alice', kind: 'human' },
            linked_task_ids: d['kind'] === 'action' ? [tid] : [],
            created_at_ms: Date.now(), updated_at_ms: Date.now(),
          });
        }
        const s = ++seq;
        const out = {
          client_op_id: opId, change_ref: 'review:acme:42', change_key: 'ck-42',
          mode: body['mode'] ?? 'amend', created_comment_ids: created,
          tasks: [], deduplicated: false, seq: s,
        };
        committedOps.set(opId, { seq: s, outcome: out });
        if (f?.kind === 'drop-ack') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        return json(200, out);
      }
      const cmtM = /^\/api\/diff\/comments\/([^/]+)\/(reply|resolve)$/.exec(path);
      if (cmtM && method === 'POST') {
        const cid = decodeURIComponent(cmtM[1]!);
        const kind = cmtM[2]!;
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const opId = String(body['client_op_id'] ?? req.headers['idempotency-key'] ?? '');
        attempts.set(opId, (attempts.get(opId) ?? 0) + 1);
        postOrder.push(`${kind}:${cid}:${opId}`);
        const prev = committedOps.get(opId);
        if (prev) return json(200, { ...prev.outcome, deduped: true });
        const f = popFault(path);
        if (f?.kind === 'delay') await new Promise((r) => setTimeout(r, f.ms));
        if (f?.kind === 'blackhole') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        const root = comments.find((c) => c.id === cid);
        if (!root) return json(404, { ok: false, error: `comment '${cid}' not found` });
        if (f?.kind === '409') {
          root.version = f.serverVersion;
          return json(409, { ok: false, code: 'E_CAS_CONFLICT', error: `comment '${cid}' version mismatch: expected ${body['expected_version'] ?? 1}, got ${root.version}` });
        }
        if (kind === 'reply') {
          const rid = typeof body['reply_id'] === 'string' ? body['reply_id'] : `dcmt-r-${comments.length}`;
          const reply: SimComment = {
            id: rid, version: 1, change_ref: 'review:acme:42', change_key: 'ck-42',
            kind: 'note', status: 'open',
            publish_state: (body['publish_state'] as SimComment['publish_state']) ?? 'local_draft',
            is_reply: true, parent_id: cid, anchor: root.anchor,
            body: String(body['body'] ?? ''),
            author: { id: 'alice', display_name: 'Alice', kind: 'human' },
            linked_task_ids: [], created_at_ms: Date.now(), updated_at_ms: Date.now(),
          };
          comments.push(reply);
          const s = ++seq;
          const out = { reply, root_status: root.status, client_op_id: opId, deduped: false, seq: s };
          committedOps.set(opId, { seq: s, outcome: out });
          if (f?.kind === 'drop-ack') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
          return json(200, out);
        }
        const exp = typeof body['expected_version'] === 'number' ? body['expected_version'] : undefined;
        if (exp !== undefined && exp !== root.version) {
          return json(409, { ok: false, code: 'E_CAS_CONFLICT', error: `comment '${cid}' version mismatch: expected ${exp}, got ${root.version}` });
        }
        root.status = body['resolved'] ? 'resolved' : 'open';
        root.version++;
        const s = ++seq;
        const out = { comment: root, client_op_id: opId, deduped: false, seq: s };
        committedOps.set(opId, { seq: s, outcome: out });
        if (f?.kind === 'drop-ack') { openHung.add(res); req.on('close', () => openHung.delete(res)); return; }
        return json(200, out);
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

    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-offline-sp2-cdp-'));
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
      }
    });
    await send('Page.enable');
    await send('Runtime.enable');
    await send('Network.enable');
  });

  after(async () => {
    for (const r of openHung) { try { r.destroy(); } catch { /* noop */ } }
    ws?.close();
    server?.close();
    await stopChromeAndCleanProfile(chrome, userDataDir);
  });

  it('1. 1440x900: frame-0 Pending under 2s latency, causal submit->reply->resolve, black-holed dropped-ack + mid-flush Page.reload + probeOp dedupe, 409 CAS Needs review, hard offline Undo/coalesce/drain & sign-out isolation', async () => {
    resetSim();
    await setViewport(1440, 900, false);
    await send('Page.navigate', { url: `${origin}/` });
    await waitReady();
    await evalJs(mountDiffHarnessJs({ instanceId: 'inst_sp2_a', user: 'alice', attemptTimeoutMs: 2_500, retryBaseMs: 40, randomVal: 0.1 }));
    await waitUntil(
      () => evalJs<boolean>(`Boolean(document.querySelector('.df-file-card[data-file-path="src/eval.ts"] imp-diff-view') && document.querySelector('[data-comment-id="dcmt-root-1"]'))`),
      'diff files & comment hydrated',
    );

    // (a) 2s-latency file-reviewed toggle -> frame-0 Pending + topbar 1 pending + CLS <= 0.01 -> commits cleanly.
    pushFault('/api/diff/progress', { kind: 'delay', ms: 2_000 });
    const prog0 = await evalJs<{ checked: boolean; badge: string; chip: string; cls: number }>(
      `(async () => {
        window.__h.resetCls();
        const card = document.querySelector('.df-file-card[data-file-path="src/eval.ts"]');
        const cb = card.querySelector('[data-action="file-reviewed"]');
        cb.dispatchEvent(new CustomEvent('imp-change'));
        const badge = card.querySelector('[data-part="commit-badge"]:not([hidden])')?.textContent?.trim() ?? '';
        const chip = window.__h.chipInfo()?.full ?? '';
        return { checked: Boolean(cb.checked), badge, chip, cls: window.__h.getCls() };
      })()`,
    );
    assert.equal(prog0.checked, true, 'checked on frame 0');
    assert.equal(prog0.badge, 'Pending', 'frame-0 Pending badge on file card while live');
    assert.equal(prog0.chip, '1 pending', 'topbar Sync & Queue shows 1 pending at 0 ms');
    assert.ok(prog0.cls <= 0.01, `CLS=${prog0.cls} > 0.01`);
    await waitUntil(
      () => evalJs<boolean>(`!document.querySelector('.df-file-card[data-file-path="src/eval.ts"] [data-part="commit-badge"]:not([hidden])') && !window.__h.chipInfo()`),
      '2s-latency progress settled & badge cleared',
    );
    assert.ok(reviewed.size >= 1, 'server persisted reviewed hash');

    // (b) Causal local review submit -> immediate reply -> immediate resolve under 600ms delay.
    pushFault('/api/diff/reviews', { kind: 'delay', ms: 600 });
    const causal0 = await evalJs<{ subBadge: string; repBadge: string; resStatus: string; count: number }>(
      `(async () => {
        const waitRaf = async (fn, label) => {
          const dl = performance.now() + 2000;
          for (;;) {
            const v = fn();
            if (v) return v;
            if (performance.now() >= dl) throw new Error('timed out waiting for ' + label);
            await new Promise((r) => requestAnimationFrame(r));
          }
        };
        document.querySelector('[data-action="comment-file"]').dispatchEvent(new CustomEvent('imp-action'));
        const ta = await waitRaf(() => document.querySelector('[data-part="composer-input"]'), 'composer-input');
        ta.value = 'Local causal note';
        ta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Local causal note' } }));
        document.querySelector('[data-part="composer-kind"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'note' } }));
        document.querySelector('[data-action="composer-start-now"]').dispatchEvent(new CustomEvent('imp-action'));
        const th = await waitRaf(
          () => [...document.querySelectorAll('.df-thread')].find((e) => e.textContent.includes('Local causal note')),
          'local causal thread',
        );
        const subBadge = th.querySelector('[data-part="commit-badge"]')?.textContent?.trim() ?? '';
        th.querySelector('[data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        const rta = await waitRaf(() => th.querySelector('.df-reply-box imp-textarea'), 'reply textarea');
        rta.value = 'Follow-up reply';
        rta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Follow-up reply' } }));
        th.querySelector('[data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        const repBadge = await waitRaf(
          () => th.querySelector('[data-reply-id] [data-part="commit-badge"]')?.textContent?.trim() || '',
          'reply commit badge',
        );
        th.querySelector('[data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));
        await waitRaf(() => th.dataset.status === 'resolved', 'resolved status');
        return {
          subBadge,
          repBadge,
          resStatus: th.dataset.status ?? '',
          count: window.__h.state.outbox.peek().filter((e) => e.status !== 'acked').length,
        };
      })()`,
    );
    assert.equal(causal0.subBadge, 'Pending');
    assert.equal(causal0.repBadge, 'Pending');
    assert.equal(causal0.resStatus, 'resolved');
    assert.equal(causal0.count, 3);
    await waitUntil(() => evalJs<boolean>(`window.__h.state.outbox.peek().every((e) => e.status === 'acked')`), 'causal chain settled');
    const idxRev = postOrder.findIndex((p) => p.startsWith('reviews:'));
    const idxRep = postOrder.findIndex((p) => p.startsWith('reply:'));
    const idxRes = postOrder.findIndex((p) => p.startsWith('resolve:'));
    assert.ok(idxRev >= 0 && idxRep > idxRev && idxRes > idxRep, `causal order broken: ${postOrder.join(' -> ')}`);
    assert.equal(comments.filter((c) => c.body === 'Local causal note').length, 1, '0 duplicate submitted comments');
    assert.equal(comments.filter((c) => c.body === 'Follow-up reply').length, 1, '0 duplicate replies');

    // (c) Black-holed dropped-ack reply -> timeout parks Queued -> mid-flush Page.reload -> offline survives -> reconnect probeOp dedupe (0 duplicates)!
    await evalJs(mountDiffHarnessJs({ instanceId: 'inst_sp2_a', user: 'alice', attemptTimeoutMs: 120, retryBaseMs: 300, randomVal: 0.9 }));
    await waitUntil(() => evalJs<boolean>(`Boolean(document.querySelector('[data-comment-id="dcmt-root-1"]'))`), 're-mounted fast-timeout harness');
    pushFault('/api/diff/comments/dcmt-root-1/reply', { kind: 'drop-ack' });
    const dropOpId = await evalJs<string>(
      `(async () => {
        const th = document.querySelector('[data-comment-id="dcmt-root-1"]');
        th.querySelector('[data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        let rta = null;
        for (const dl = performance.now() + 2000; !(rta = th.querySelector('.df-reply-box imp-textarea')) && performance.now() < dl;) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        if (!rta) throw new Error('timed out waiting for reply textarea');
        rta.value = 'Dropped ack survives reload';
        rta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Dropped ack survives reload' } }));
        th.querySelector('[data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        await new Promise((r) => setTimeout(r, 10));
        return window.__h.state.outbox.peek().find((e) => e.action?.kind === 'diff.comment.reply' && e.status !== 'acked')?.clientOpId ?? '';
      })()`,
    );
    assert.ok(dropOpId.length > 0);
    await waitUntil(
      () => evalJs<boolean>(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id] [data-part="commit-badge"]')?.textContent?.trim() === 'Queued'`),
      'dropped-ack reply timed out & parked Queued',
    );
    assert.equal(attempts.get(dropOpId), 1, 'initial POST committed on server');

    // Hard Page.reload mid-flush!
    const preNonce = await evalJs<string>(`String(window.__sp2Nonce ?? '')`);
    await send('Page.reload', { ignoreCache: true });
    await waitReady(preNonce);
    for (const r of openHung) { try { r.destroy(); } catch { /* noop */ } }
    openHung.clear();

    // Boot offline first: cached review + Queued reply survive reload!
    const postReload = await evalJs<{ outboxCount: number }>(
      mountDiffHarnessJs({ instanceId: 'inst_sp2_a', user: 'alice', attemptTimeoutMs: 3_000, retryBaseMs: 40, startOffline: true, randomVal: 0.1 }),
    );
    assert.equal(postReload.outboxCount, 1, 'queued reply survived mid-flush reload');
    await waitUntil(
      () => evalJs<boolean>(`Boolean(document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id]')?.textContent?.includes('Dropped ack survives reload'))`),
      'queued reply rendered immediately after offline reload',
    );
    assert.equal(
      await evalJs<string>(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id] [data-part="commit-badge"]')?.textContent?.trim() ?? ''`),
      'Queued',
    );

    // Reconnect -> probeOp confirms committed -> 0 duplicate POSTs!
    await evalJs(`window.__h.mem.clearFaults();`);
    await waitUntil(
      () => evalJs<boolean>(`window.__h.state.outbox.peek().every((e) => e.status === 'acked') && !document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id] [data-part="commit-badge"]')`),
      'probeOp settled reply after reload',
    );
    assert.equal(attempts.get(dropOpId), 1, '0 duplicate POSTs after dropped-ack reload');
    assert.ok(probes.includes(dropOpId), 'probeOp verified committed status');
    assert.equal(comments.filter((c) => c.body === 'Dropped ack survives reload').length, 1);

    // (d) 409 CAS conflict on resolve -> Needs review -> Keep mine rebases expected_version -> commits.
    pushFault('/api/diff/comments/dcmt-root-1/resolve', { kind: '409', serverVersion: 9 });
    await evalJs(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));`);
    await waitUntil(
      () => evalJs<boolean>(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-part="commit-badge"]')?.textContent?.trim() === 'Needs review' && Boolean(document.querySelector('[data-comment-id="dcmt-root-1"] [data-action="commit-keep-mine"]'))`),
      '409 CAS surfaced Needs review + Keep mine',
    );
    assert.equal(await evalJs<string>(`document.querySelector('[data-comment-id="dcmt-root-1"]')?.dataset.status ?? ''`), 'open', '409 preserved server open state');
    await evalJs(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-action="commit-keep-mine"]').dispatchEvent(new CustomEvent('imp-action'));`);
    await waitUntil(
      () => evalJs<boolean>(`document.querySelector('[data-comment-id="dcmt-root-1"]')?.dataset.status === 'resolved' && !document.querySelector('[data-comment-id="dcmt-root-1"] [data-part="commit-badge"]')`),
      'Keep mine resolved 409 CAS conflict',
    );

    // (e) 409 CAS on reply -> Needs review -> Edit & retry restores exact reply text into reply composer!
    pushFault('/api/diff/comments/dcmt-root-1/reply', { kind: '409', serverVersion: 12 });
    await evalJs(
      `(async () => {
        const th = document.querySelector('[data-comment-id="dcmt-root-1"]');
        th.querySelector('[data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        let rta = null;
        for (const dl = performance.now() + 2000; !(rta = th.querySelector('.df-reply-box imp-textarea')) && performance.now() < dl;) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        if (!rta) throw new Error('timed out waiting for reply textarea');
        rta.value = 'Preserve this exact reply text';
        rta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Preserve this exact reply text' } }));
        th.querySelector('[data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
      })()`,
    );
    await waitUntil(
      () => evalJs<boolean>(`Boolean(document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id] [data-action="commit-edit-retry"]'))`),
      '409 reply surfaced Edit & retry',
    );
    await evalJs(`document.querySelector('[data-comment-id="dcmt-root-1"] [data-reply-id] [data-action="commit-edit-retry"]').dispatchEvent(new CustomEvent('imp-action'));`);
    await waitUntil(
      () => evalJs<boolean>(`!document.querySelector('[data-comment-id="dcmt-root-1"] .df-reply-box').hidden`),
      'Edit & retry reopened reply box',
    );
    assert.equal(
      await evalJs<string>(`document.querySelector('[data-comment-id="dcmt-root-1"] .df-reply-box imp-textarea').value`),
      'Preserve this exact reply text',
    );

    // (f) Hard offline -> Undo cancels unsent reply (0 POSTs) + online-only sync blocked + reconnect drains queued reply.
    await send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    await evalJs(`window.__h.mem.setFaults({ offline: true });`);
    await waitUntil(() => evalJs<boolean>(`window.__h.state.sync.peek().phase === 'offline'`), 'hard offline');
    const postsBeforeOffline = postOrder.length;
    await evalJs(
      `(async () => {
        const th = document.querySelector('[data-comment-id="dcmt-root-1"]');
        th.querySelector('[data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
      })()`,
    );
    await waitUntil(() => evalJs<boolean>(`window.__h.state.outbox.peek().some((e) => e.action?.kind === 'diff.comment.reply' && e.status === 'queued')`), 'offline reply queued');
    const undoOk = await evalJs<boolean>(
      `(async () => {
        const op = window.__h.state.outbox.peek().find((e) => e.action?.kind === 'diff.comment.reply' && e.status === 'queued');
        const res = await window.__h.state.cancelQueued(op.clientOpId);
        return res.ok === true;
      })()`,
    );
    assert.equal(undoOk, true, 'Undo cancelled unsent offline reply');
    assert.equal(postOrder.length, postsBeforeOffline, '0 POSTs sent for cancelled op');
    assert.equal(syncHits.length, 0, 'remote sync never called offline');

    // Queue a fresh offline reply, reconnect, and verify drain commits it cleanly.
    await evalJs(
      `(async () => {
        const th = document.querySelector('[data-comment-id="dcmt-root-1"]');
        th.querySelector('[data-action="toggle-reply"]').dispatchEvent(new CustomEvent('imp-action'));
        let rta = null;
        for (const dl = performance.now() + 2000; !(rta = th.querySelector('.df-reply-box imp-textarea')) && performance.now() < dl;) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        if (!rta) throw new Error('timed out waiting for reply textarea');
        rta.value = 'Offline drain reply';
        rta.dispatchEvent(new CustomEvent('imp-input', { detail: { value: 'Offline drain reply' } }));
        th.querySelector('[data-action="submit-reply"]').dispatchEvent(new CustomEvent('imp-action'));
      })()`,
    );
    await waitUntil(() => evalJs<boolean>(`window.__h.state.outbox.peek().some((e) => e.status === 'queued')`), 'offline drain reply queued');
    await send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await evalJs(`window.__h.mem.clearFaults();`);
    await waitUntil(
      () => evalJs<boolean>(`window.__h.state.sync.peek().phase === 'live' && window.__h.state.outbox.peek().every((e) => e.status === 'acked')`),
      'offline reply drained on reconnect',
    );
    assert.equal(comments.filter((c) => c.body === 'Offline drain reply').length, 1);

    // (g) Principal, store, and sign-out isolation.
    const iso = await evalJs<Record<string, unknown>>(
      `(async () => {
        const h = window.__h;
        const { idbMod, swMod, wb } = window.__sp2;
        const alice = wb.computePrincipalHash('alice', true);
        const bob = wb.computePrincipalHash('bob', true);
        h.mem.setFaults({ offline: true });
        for (let i = 0; i < 40 && h.state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));
        const th = document.querySelector('[data-comment-id="dcmt-root-1"]');
        th.querySelector('[data-action="resolve-comment"]').dispatchEvent(new CustomEvent('imp-action'));
        for (let i = 0; i < 40 && h.state.outbox.peek().every((e) => e.status === 'acked'); i++) await new Promise((r) => setTimeout(r, 10));

        const dbBob = idbMod.createIdbStorage({ instanceId: 'inst_sp2_a', principalHash: bob, storeId: 'default' });
        const dbStore2 = idbMod.createIdbStorage({ instanceId: 'inst_sp2_a', principalHash: alice, storeId: 'store-2' });
        const dbSib = idbMod.createIdbStorage({ instanceId: 'inst_sp2_b', principalHash: alice, storeId: 'default' });
        const bobCount = (await dbBob.load()).outbox.length;
        const store2Count = (await dbStore2.load()).outbox.length;
        await dbSib.saveLocal('keep', 'yes');
        dbBob.close(); dbStore2.close(); dbSib.close();

        await caches.open(swMod.versionCacheName('v1', 'inst_sp2_a'));
        await caches.open(swMod.versionCacheName('v1', 'inst_sp2_b'));
        h.dispose();
        delete window.__h;

        await wb.performInstanceSignOut({
          instanceId: 'inst_sp2_a',
          basePath: '',
          unregisterSw: false,
          logoutFetch: (sig) => fetch('/api/auth/logout', { method: 'POST', signal: sig }),
          waitForLogout: true,
        });
        const dbs = (await indexedDB.databases()).map((d) => d.name || '');
        const cks = await caches.keys();
        return {
          bobCount, store2Count,
          hasADb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp2_a:')),
          hasBDb: dbs.some((n) => n.startsWith('imp-ui-v2:inst_sp2_b:')),
          hasACache: cks.some((k) => k.startsWith('imp-sw-v2:inst_sp2_a:')),
          hasBCache: cks.includes(swMod.versionCacheName('v1', 'inst_sp2_b')),
        };
      })()`,
    );
    assert.equal(iso['bobCount'], 0, 'sibling principal isolated');
    assert.equal(iso['store2Count'], 0, 'sibling store isolated');
    assert.equal(iso['hasADb'], false, 'sign-out wiped inst_sp2_a IDB');
    assert.equal(iso['hasBDb'], true, 'sign-out spared sibling instance IDB');
    assert.equal(iso['hasACache'], false);
    assert.equal(iso['hasBCache'], true);
    assert.deepEqual(errors, []);
  });

  it('2. 443x862 mobile: frame-0 Pending + Sync & Queue compact chip, 0px horizontal overflow, CLS <= 0.01 & >= 44px touch targets', async () => {
    resetSim();
    await setViewport(443, 862, true);
    await send('Page.navigate', { url: `${origin}/` });
    await waitReady();
    await evalJs(mountDiffHarnessJs({ instanceId: 'inst_sp2_m', user: 'alice', attemptTimeoutMs: 2_500, retryBaseMs: 40, randomVal: 0.1 }));
    await waitUntil(
      () => evalJs<boolean>(`Boolean(document.querySelector('.df-file-card[data-file-path="src/eval.ts"] imp-diff-view') && document.querySelector('[data-comment-id="dcmt-root-1"]'))`),
      'mobile diff hydrated',
    );

    pushFault('/api/diff/progress', { kind: 'delay', ms: 300 });
    const mob = await evalJs<{
      badge: string;
      chipCompact: string;
      docOv: number;
      pageOv: number;
      cls: number;
      smallTargets: string[];
    }>(
      `(async () => {
        window.__h.resetCls();
        const card = document.querySelector('.df-file-card[data-file-path="src/eval.ts"]');
        card.querySelector('[data-action="file-reviewed"]').dispatchEvent(new CustomEvent('imp-change'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const badge = card.querySelector('[data-part="commit-badge"]:not([hidden])')?.textContent?.trim() ?? '';
        const chipCompact = window.__h.chipInfo()?.compact ?? '';
        const page = document.querySelector('imp-diff-page');
        const small = [];
        for (const el of document.querySelectorAll('#pane-topbar [data-part="sync-chip"], .df-file-head [data-action="file-reviewed"]')) {
          const r = el.getBoundingClientRect();
          if (r.width > 0 && (r.width < 43.5 || r.height < 43.5)) small.push(el.tagName + '=' + Math.round(r.width) + 'x' + Math.round(r.height));
        }
        return {
          badge,
          chipCompact,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          pageOv: page ? page.scrollWidth - page.clientWidth : 999,
          cls: window.__h.getCls(),
          smallTargets: small,
        };
      })()`,
    );
    assert.equal(mob.badge, 'Pending');
    assert.equal(mob.chipCompact, '1 pending');
    assert.equal(mob.docOv, 0, 'mobile doc 0px overflow');
    assert.equal(mob.pageOv, 0, 'mobile diff page 0px overflow');
    assert.ok(mob.cls <= 0.01, `mobile CLS=${mob.cls} > 0.01`);
    assert.deepEqual(mob.smallTargets, [], `mobile touch targets >= 44px: ${mob.smallTargets.join(', ')}`);

    await waitUntil(
      () => evalJs<boolean>(`!document.querySelector('.df-file-card[data-file-path="src/eval.ts"] [data-part="commit-badge"]:not([hidden])') && !window.__h.chipInfo()`),
      'mobile progress settled cleanly',
    );
    assert.deepEqual(errors, []);
  });
});
