/**
 * Live headless Chrome CDP regression suite for task-6342 (inline feed reply count &
 * reply-to-thread omnibox focus with zero modal/popup).
 *
 * Mounts the real compiled `workbench.shell` (+ `workbench.omnibox`, `topbar`, `bottombar`)
 * together with the real compiled `swarm.feed` and `swarm.thread` directly from workspace `dist/`
 * backed by `@imp/core/transports/memory.js` + `@imp/core/state.js` (zero stale-binary dependency).
 *
 * Honors `IMP_REQUIRE_CDP=1`, `IMP_CHROME_BIN`, `SWARM_TMP_ROOT`, and optional `IMP_SAVE_SHOTS_DIR`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from 'node:fs';
import {createServer, type Server} from 'node:http';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';
import {
  auditFocusVisible,
  auditLayoutDensity,
  CLS_OBSERVER_INIT_JS,
  resetDensityCls,
} from '../../../../clients/web/tests/density_audit.ts';
import {stopChromeAndCleanProfile} from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_DIR = resolve(SWARM_UI_DIR, '../../..');
const UI_DIR = join(REPO_DIR, 'clients', 'web');
const WB_UI_DIR = join(REPO_DIR, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOTS_DIR = process.env['IMP_SAVE_SHOTS_DIR']?.trim() || '';

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

const CHROME_BIN = findChrome();
const SKIP_CDP =
  !CHROME_BIN && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as {
  asset_manifest_hash: string;
  assets: Record<string, {mime: string}>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(
      UI_DIR,
      `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`,
    );
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/swarm/': `${origin}/plugin-assets/swarm/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      const rel = key.slice('ui/core/'.length);
      const url = `${base}/core/${rel}`;
      imports[`@imp/core/${rel}`] = url;
      imports[`@imp/core/${rel.slice(0, -3)}`] = url;
    } else if (key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      const url = `${base}/components/${rel}`;
      imports[`@imp/components/${rel}`] = url;
      imports[`@imp/components/${rel.slice(0, -3)}`] = url;
    }
  }
  // Test-only in-memory transport is excluded from asset_manifest.json when packed; map directly.
  imports['@imp/core/transports/memory.js'] =
    `${base}/core/transports/memory.js`;
  return JSON.stringify({imports}).replace(/</g, '\\u003c');
}

function buildHtml(origin: string): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = [
    'shell.css',
    'topbar.css',
    'bottombar.css',
    'omnibox.css',
    'feedback.css',
    'settings.css',
  ]
    .map(
      (c) =>
        `  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`,
    )
    .join('\n');
  // Match clients/web/src/asset_pack.rs canonical_plugin_style_keys (sorted ui/dist/*.css).
  const swCss = readdirSync(SWARM_DIST_DIR)
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map(
      (c) =>
        `  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`,
    )
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>task-6342 feed reply &amp; thread CDP</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${wbCss}
${swCss}
  <style>
    html, body, #imp-root { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; overflow: hidden; }
  </style>
  <script>
    (() => {
      // Anchor the page clock to a deterministic same-year afternoon (2026-12-29T12:00:00Z)
      // with a monotonic real-time offset so timers/dwell/backoff deltas advance normally while
      // the seeded 2026-12-20..26 fixtures stay prior-day same-year across every calendar date
      // and timezone (including Jan 1 rollovers).
      const RealDate = globalThis.Date;
      const baseReal = RealDate.now();
      const delta = RealDate.UTC(2026, 11, 29, 12, 0, 0) - baseReal;
      const shiftedNow = () => RealDate.now() + delta;
      globalThis.Date = new Proxy(RealDate, {
        construct(target, args, newTarget) {
          return args.length === 0
            ? Reflect.construct(target, [shiftedNow()], newTarget)
            : Reflect.construct(target, args, newTarget);
        },
        apply() {
          return new RealDate(shiftedNow()).toString();
        },
        get(target, prop, receiver) {
          if (prop === 'now') return shiftedNow;
          return Reflect.get(target, prop, receiver);
        },
      });
    })();
  </script>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module">
    import { signal, effect } from '@imp/core/reactive.js';
    import { createIdbStorage } from '@imp/core/idb.js';
    import { createState } from '@imp/core/state.js';
    import { createMemoryTransport } from '@imp/core/transports/memory.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { getResolvedTheme } from '@imp/theme';
    import { mountWorkbench, createMemoryUrlDriver, createWorkbenchIdbStateStorage, createWorkbenchLocalStateStorage } from '@plugin/workbench/index.js';
    import * as swarm from '@plugin/swarm/index.js';

    const qp = new URLSearchParams(location.search);
    const usePersist = qp.get('persist') === '1';
    const seedExtra = qp.get('extra') === '1';
    const seedScroll72 = qp.get('scroll72') === '1';
    const strictEdges = qp.get('strictEdges') === '1';
    const btwMode = qp.get('btw') === '1';
    const targetMode = qp.get('targeting') === '1' || btwMode;
    const sourceViewMode = qp.get('sourceView') === '1' || targetMode;
    const legacyIdbName = qp.get('legacyIdb') || '';
    const baseTransport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-6342' });
    const rejectedCommits = [];
    const committedEdges = [];
    const transport = strictEdges ? {
      ...baseTransport,
      connect: (...a) => baseTransport.connect(...a),
      snapshot: (...a) => baseTransport.snapshot(...a),
      probe: (...a) => baseTransport.probe(...a),
      async commit(req, signal) {
        for (const op of req.ops) {
          if ('PutEdge' in op) {
            const k = (op.PutEdge.kind ?? '').trim();
            if (!k || k.toLowerCase() === 'reply_to') {
              const message = !k
                ? 'edge kind must not be empty'
                : "commit vetoed by 'oop.swarm': plugin 'swarm' event/handle: rpc error -32600: legacy edge kind '" + k + "' is retired; use canonical 'replies_to'";
              rejectedCommits.push({ clientOpId: req.clientOpId, kind: k, message });
              return { ok: false, kind: 'permission', status: 403, message, sent: true };
            }
          }
        }
        const r = await baseTransport.commit(req, signal);
        if (r.ok) {
          for (const op of req.ops) {
            if ('PutEdge' in op) committedEdges.push(op.PutEdge);
          }
        }
        return r;
      },
    } : baseTransport;
    let idbHandle = null;
    if (legacyIdbName) {
      idbHandle = createIdbStorage({ instanceId: legacyIdbName, principalHash: 'jdoe', storeId: 'default', indexedDB: window.indexedDB });
      if (qp.get('seedLegacy') === '1') {
        const legacyFail = {
          clientOpId: 'legacy-fail-op-1',
          storeId: 'default',
          door: 'two-way',
          dependsOn: [],
          preconditions: [{ NodeVersion: { id: 'msg-legacy-fail-1', expected: 0 } }],
          ops: [
            { PutNode: { id: 'msg-legacy-fail-1', tags: ['message'], body: { body: 'Well? lets get started', author: 'human:jdoe', created_at: Date.UTC(2026, 11, 20, 5, 10, 0), client_op_id: 'legacy-fail-op-1', thread_id: 'msg-one', reply_to: 'msg-one' } } },
            { PutEdge: { src: 'msg-legacy-fail-1', dst: 'node:msg-one', kind: 'reply_to' } },
            { EmitEvent: { kind: 'message', target: 'msg-one', payload: { message_id: 'msg-legacy-fail-1', client_op_id: 'legacy-fail-op-1', reply_to: 'msg-one' } } },
          ],
          baseSnapshot: {},
          status: 'failed',
          attempts: 1,
          createdAt: Date.UTC(2026, 11, 20, 5, 10, 0),
          error: { kind: 'permission', message: "commit vetoed by 'oop.swarm': plugin 'swarm' event/handle: rpc error -32600: legacy edge kind 'reply_to' is retired; use canonical 'replies_to'" },
        };
        const legacyQueued = {
          clientOpId: 'legacy-queued-op-1',
          storeId: 'default',
          door: 'two-way',
          dependsOn: [],
          preconditions: [{ NodeVersion: { id: 'msg-legacy-queued-1', expected: 0 } }],
          ops: [
            { PutNode: { id: 'msg-legacy-queued-1', tags: ['message'], body: { body: 'Queued offline reply drained', author: 'human:jdoe', created_at: Date.UTC(2026, 11, 20, 5, 9, 0), client_op_id: 'legacy-queued-op-1', thread_id: 'msg-zero', reply_to: 'msg-zero' } } },
            { PutEdge: { src: 'msg-legacy-queued-1', dst: 'node:msg-zero', kind: 'reply_to' } },
            { EmitEvent: { kind: 'message', target: 'msg-zero', payload: { message_id: 'msg-legacy-queued-1', client_op_id: 'legacy-queued-op-1', reply_to: 'msg-zero' } } },
          ],
          baseSnapshot: {},
          status: 'queued',
          attempts: 0,
          createdAt: Date.UTC(2026, 11, 20, 5, 9, 0),
        };
        await idbHandle.saveOutbox([legacyQueued, legacyFail]);
      }
    }
    const pageAc = new AbortController();
    const storage = idbHandle
      ? createWorkbenchIdbStateStorage({ idb: idbHandle, getActiveViewId: () => 'chat' })
      : (usePersist ? createWorkbenchLocalStateStorage(window.localStorage) : null);
    const memState = createState({ storeId: 'default', transport, storage, channelFactory: null, url: null });
    await memState.ready;

    const baseTs = Date.UTC(2026, 11, 20, 4, 30, 0);
    let seq = 0;
    const ops = [];
    const addMsg = (id, author, text, offsetMs, replyTo = null) => {
      seq += 1;
      const ts = baseTs + offsetMs;
      ops.push({
        PutNode: {
          id,
          tags: ['message'],
          body: {
            author,
            text,
            seq,
            created_at: ts,
            ...(replyTo ? { reply_to: replyTo } : {}),
          },
        },
      });
      if (replyTo) {
        ops.push({ PutEdge: { src: id, kind: 'replies_to', dst: 'node:' + replyTo.replace(/^node:/, '') } });
      }
    };

    // Seed: 0 replies (long), 0 replies (short 'Testing?'), 1 reply (short 'Testing?'),
    // compact consecutive-author 1 reply, and 128 replies (plural + tabular-nums).
    addMsg('msg-long-zero', 'worker1', '[task] task-fb-node-1797740357549-1 updated (todo -> in_progress) by agent:worker1 with a detailed status update.', 0);
    addMsg('msg-zero', 'alex', 'Testing?', 10 * 60_000);
    addMsg('msg-compact-one', 'alex', 'Follow-up note in the same 5-minute window.', 11 * 60_000);
    addMsg('msg-one', 'jdoe', 'Testing?', 20 * 60_000);
    addMsg('msg-many', 'lead', 'High-traffic architecture thread checking inline plural count alignment and overflow.', 30 * 60_000);

    addMsg('reply-1-of-one', 'lead', 'First reply on msg-one', 22 * 60_000, 'msg-one');
    addMsg('reply-1-of-compact', 'worker1', 'Ack on compact follow-up', 22 * 60_000 + 5_000, 'msg-compact-one');
    for (let i = 1; i <= 128; i++) {
      addMsg('reply-many-' + i, i % 2 === 0 ? 'worker1' : 'reviewer', 'Reply #' + i, 30 * 60_000 + i * 1_000, 'msg-many');
    }
    if (seedExtra) {
      for (let i = 129; i <= 145; i++) {
        addMsg('reply-many-' + i, i % 2 === 0 ? 'worker1' : 'reviewer', 'Unread follow-up #' + i + ' with enough context to verify scrolling.', 35 * 60_000 + i * 1_000, 'msg-many');
      }
      addMsg('reply-2-of-one', 'worker1', 'New reply on msg-one', 36 * 60_000, 'msg-one');
      addMsg('reply-3-of-one', 'human:jdoe', 'Own reply on msg-one', 36 * 60_000 + 1_000, 'msg-one');
      addMsg('reply-2-of-compact', 'reviewer', 'Unread reply on compact row', 36 * 60_000 + 2_000, 'msg-compact-one');
    }

    if (seedScroll72) {
      ops.push({
        PutNode: {
          id: 'channel:ops',
          tags: ['channel', 'user_channel'],
          body: { source: 'user', name: 'ops', label: 'ops', description: 'Ops channel', created_at: baseTs, updated_at: baseTs },
        },
      });
      for (let i = 1; i <= 40; i++) {
        addMsg('msg-s72-' + i, i % 2 === 0 ? 'lead' : 'worker1', 'Scroll fixture message #' + i + ' — ' + 'readable context line for variable height wrapping. '.repeat((i % 3) + 1), (40 + i) * 60_000);
      }
      addMsg('reply-s72-18', 'reviewer', 'Reply on msg-s72-18', 59 * 60_000, 'msg-s72-18');
      for (let i = 1; i <= 30; i++) {
        seq += 1;
        ops.push({
          PutNode: {
            id: 'msg-ops-' + i,
            tags: ['message', 'channel:ops'],
            body: { author: 'worker1', channel: 'ops', text: 'Ops channel update #' + i + ' with enough text to overflow vertically.', seq, created_at: baseTs + (90 + i) * 60_000 },
          },
        });
      }
    }

    if (targetMode) {
      ops.push(
        {
          PutNode: {
            id: 'channel:ops',
            tags: ['channel', 'user_channel', 'channel:ops'],
            body: { source: 'user', name: 'ops', label: 'ops', description: 'Release operations', created_at: baseTs, updated_at: baseTs },
          },
        },
        {
          PutNode: {
            id: 'channel:imp::flywheel',
            tags: ['channel', 'plugin_channel', 'channel:imp::flywheel'],
            body: { source: 'plugin', name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', description: 'Landing pipeline', enabled: true, show_in_chat: true },
          },
        },
        {
          PutNode: {
            id: 'channel:imp::hidden',
            tags: ['channel', 'plugin_channel', 'channel:imp::hidden'],
            body: { source: 'plugin', name: 'imp::hidden', label: 'imp::hidden', plugin: 'hidden', description: 'Hidden', enabled: true, show_in_chat: false },
          },
        },
      );
    }

    const seedRes = await transport.commit({ storeId: 'default', clientOpId: 'seed-6342', preconditions: [], ops }, pageAc.signal);
    if (!seedRes.ok) throw new Error('seed failed: ' + JSON.stringify(seedRes));

    if (btwMode) {
      const btwCalls = [];
      const btwByOp = new Map();
      window.__btw = { calls: btwCalls, nextError: null, offline: false };
      await transport.commit({
        storeId: 'default',
        clientOpId: 'seed-btw-task',
        preconditions: [],
        ops: [
          { PutNode: { id: 'task-42', tags: ['task', 'status:in_progress'], body: { title: 'Cache rollout', thread_id: 'msg-one' } } },
          { PutNode: { id: 'msg-wait', tags: ['message', 'waiting:human:jdoe'], body: { author: 'lead', text: 'Waiting parent thread', seq: ++seq, created_at: baseTs + 31 * 60_000 } } },
          { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { role: 'lead', meta: { liveness: 'online', active_turn: true, active_phase: 'working', active_thread: 'msg-many', heartbeat_ms: Date.now() } } } },
          { PutNode: { id: 'agent:lead-f-9', tags: ['actor', 'agent', 'ephemeral', 'role:lead', 'fork_of:lead'], body: { role: 'lead', meta: { liveness: 'online', fork_of: 'lead', fork_read_only: true, active_turn: false, heartbeat_ms: Date.now() } } } },
        ],
      }, pageAc.signal);
      const origFetch = window.fetch.bind(window);
      window.fetch = async (input, init) => {
        const url = typeof input === 'string' ? input : input.url;
        if (!url.includes('/api/reply')) return origFetch(input, init);
        const body = JSON.parse(String(init?.body ?? '{}'));
        const opId = body.client_op_id || 'op-' + (++seq);
        if (window.__btw.offline) throw new TypeError('Failed to fetch');
        if (window.__btw.nextError) {
          const err = window.__btw.nextError;
          window.__btw.nextError = null;
          return new Response(JSON.stringify({ error: err.message }), { status: err.status, headers: { 'content-type': 'application/json' } });
        }
        btwCalls.push({ ...body });
        if (btwByOp.has(opId)) return new Response(JSON.stringify({ ...btwByOp.get(opId), deduped: true }), { status: 200, headers: { 'content-type': 'application/json' } });
        const bid = body.branch_id || ('branch-' + (++seq));
        const mid = 'node-btw-' + (++seq);
        const pid = body.node_id || body.thread_id || null;
        const pKind = body.node_id ? 'task' : (pid ? 'thread' : null);
        const pLabel = pid === 'task-42' ? 'Cache rollout' : (pid === 'msg-many' ? 'High-traffic architecture thread' : (pid === 'msg-wait' ? 'Waiting parent thread' : null));
        const now = Date.now() + seq;
        const brBody = {
          isolated: true, side_question: true, read_only: true,
          origin_channel: body.channel || 'main',
          title: body.body.replace(/\s+/g, ' ').trim().slice(0, 80),
          created_at: now,
          ...(pid ? { parent_id: pid, branch_anchor: pid, parent_kind: pKind, ...(pLabel ? { parent_label: pLabel } : {}) } : {}),
        };
        const msgTags = body.source_view ? ['message', 'view:' + body.source_view] : ['message'];
        const msgBody = { body: body.body, author: 'human:jdoe', created_at: now, thread_id: bid, ...(body.attachments?.length ? { attachments: body.attachments } : {}) };
        const cOps = [
          { PutNode: { id: bid, tags: ['branch'], body: brBody } },
          ...(pid ? [{ PutEdge: { src: bid, kind: 'forked_from', dst: 'node:' + pid } }] : []),
          { PutNode: { id: mid, tags: msgTags, body: msgBody } },
          { PutEdge: { src: mid, kind: 'replies_to', dst: 'node:' + bid } },
        ];
        const r = await baseTransport.commit({ storeId: 'default', clientOpId: 'srv-' + opId, preconditions: [], ops: cOps }, pageAc.signal);
        const resp = {
          ok: true, deduped: false, store_id: 'default',
          branch: { id: bid, tags: ['branch'], node_version: 1, owner: 'human:jdoe', updated_ms: now, ...brBody },
          message: { id: mid, tags: msgTags, version: 1, owner: 'human:jdoe', updated_at: now, body: msgBody },
          event: { seq: r.ok ? r.headSeq : seq, kind: 'message' },
        };
        btwByOp.set(opId, resp);
        return new Response(JSON.stringify(resp), { status: 201, headers: { 'content-type': 'application/json' } });
      };
    }

    const commits = [];
    const widgetErrors = [];
    const savedDrafts = {};
    const root = document.getElementById('imp-root');
    const commitFakeReply = async (input) => {
      if (window.__offlineReply) {
        return { ok: false, retryable: true, status: 0, message: 'offline' };
      }
      commits.push({
        target: input.target,
        body: input.body,
        clientOpId: input.clientOpId,
        ...(input.channel !== undefined ? { channel: input.channel } : {}),
        ...(input.sourceView !== undefined ? { sourceView: input.sourceView } : {}),
      });
      seq += 1;
      const id = 'msg-sent-' + seq;
      const replyTo = input.target.kind === 'thread' ? input.target.threadId : null;
      const sendOps = [{
        PutNode: {
          id,
          tags: input.sourceView ? ['message', 'view:' + input.sourceView] : ['message'],
          body: {
            author: 'jdoe',
            text: input.body,
            seq,
            created_at: baseTs + 40 * 60_000 + seq * 1_000,
            ...(replyTo ? { reply_to: replyTo } : {}),
          },
        },
      }];
      if (replyTo) sendOps.push({ PutEdge: { src: id, kind: 'replies_to', dst: 'node:' + replyTo.replace(/^node:/, '') } });
      const r = await transport.commit({ storeId: 'default', clientOpId: input.clientOpId, preconditions: [], ops: sendOps }, pageAc.signal);
      if (!r.ok) throw new Error('commit failed: ' + JSON.stringify(r));
      return { ok: true, messageId: id };
    };
    const wb = mountWorkbench(root, {
      connectEvents: false,
      loadPlugins: false,
      initialPages: [
        {
          id: 'chat',
          plugin: 'swarm',
          title: 'Chat',
          icon: 'message-circle',
          nav: 'primary',
          navOrder: 20,
          defaultPriority: 10,
          layout: 'split',
          widget: 'swarm.feed',
          detailWidget: 'swarm.thread',
          detailTitle: 'Thread',
          detailParam: 'thread',
          params: ['channel', 'thread', 'focus', 'q', 'filter'],
          scopeParam: 'channel',
          filterParams: ['q', 'filter'],
          unwindParams: ['thread'],
          slash: 'chat',
        },
        {
          id: 'agents',
          plugin: 'swarm',
          title: 'Agents',
          icon: 'cat',
          nav: 'primary',
          navOrder: 40,
          defaultPriority: 40,
          widget: 'swarm.agents',
          params: ['agent', 'human', 'focus', 'status', 'q'],
          unwindParams: ['agent', 'human', 'focus'],
          slash: 'agents',
        },
        ...(sourceViewMode ? [
          {
            id: 'tasks',
            plugin: 'tasks',
            title: 'Tasks',
            icon: 'check-square',
            nav: 'primary',
            navOrder: 30,
            defaultPriority: 30,
            layout: 'split',
            widget: 'tasks.board',
            detailWidget: 'tasks.detail',
            detailTitle: 'Task',
            detailParam: 'task',
            params: targetMode ? ['task', 'q'] : ['task', 'thread', 'q'],
            unwindParams: ['task'],
            slash: 'tasks',
          },
          {
            id: 'flywheel',
            plugin: 'flywheel',
            title: 'Flywheel',
            icon: 'refresh-cw',
            nav: 'primary',
            navOrder: 50,
            defaultPriority: 50,
            widget: 'flywheel.board',
            params: targetMode ? ['q'] : ['thread', 'q'],
            slash: 'flywheel',
          },
          {
            id: 'v_ops-1',
            plugin: 'views',
            title: 'Ops Board',
            icon: 'check-circle',
            nav: 'none',
            navOrder: 60,
            defaultPriority: 60,
            widget: 'views.vops',
            params: ['q'],
          },
          ...(targetMode ? [
            { id: 'views', plugin: 'views', title: 'Views', icon: 'grid', nav: 'none', navOrder: 65, defaultPriority: 65, widget: 'views.catalog', params: ['q'] },
            { id: 'quota', plugin: 'models', title: 'Quota', icon: 'gauge', nav: 'none', navOrder: 70, defaultPriority: 70, widget: 'models.quota', params: ['q'] },
            { id: 'diff', plugin: 'diff', title: 'Diff', icon: 'code', nav: 'none', navOrder: 75, defaultPriority: 75, widget: 'diff.main', params: ['q'] },
          ] : []),
        ] : []),
      ],
      ...(seedScroll72 || qp.has('thread') ? {} : { url: createMemoryUrlDriver('/') }),
      draftPersistence: targetMode
        ? { loadSync: () => ({ ...savedDrafts }), save: (m) => { for (const k of Object.keys(savedDrafts)) delete savedDrafts[k]; Object.assign(savedDrafts, m); } }
        : { loadSync: () => ({}), save: () => {} },
      backend: {
        commitReply: commitFakeReply,
        ...(sourceViewMode ? {
          uploadBlob: (file) => new Promise((resolve) => {
            window.__pendingUploads.push({ file, resolve });
          }),
        } : {}),
        async fetchBootstrap() { return { mentions: [], messages: [] }; },
        async fetchPluginManifest() { return { plugins: [] }; },
      },
    });
    if (sourceViewMode) {
      window.__pendingUploads = [];
      for (const k of ['tasks.board', 'tasks.detail', 'flywheel.board', 'views.vops', 'views.catalog', 'models.quota', 'diff.main']) {
        wb.registerWidget(k, (el) => { const d = document.createElement('div'); d.textContent = k; el.append(d); });
      }
      if (targetMode) {
        wb.registerWidget('swarm.agents', (el) => { const d = document.createElement('div'); d.textContent = 'agents'; el.append(d); });
        window.__goCmdHits = [];
        wb.registerPlugin({
          plugin: 'models',
          omniboxProviders: [{
            id: 'test.omnibox.go',
            triggers: ['>'],
            query: () => [
              { id: 'test.go:theme', label: 'Theme', description: 'Switch theme', category: 'Commands', scoreBoost: 400, onSelect: () => { window.__goCmdHits.push('theme'); } },
              { id: 'test.go:atlas', label: 'Atlas Workstream', description: 'Open workstream', category: 'Commands', scoreBoost: 400, onSelect: () => { window.__goCmdHits.push('atlas'); } },
            ],
          }],
        });
      }
    }
    const sentArgs = [];
    swarm.registerWorkbenchPlugin(wb);
    if (!strictEdges) {
      wb.dispatcher.registerCommand(null, {
        id: 'swarm.message.send',
        title: 'Send message',
        description: 'Test message sender',
        category: 'Chat',
        door: 'two-way',
        capabilities: [],
        expose: { omnibox: false },
        run: async (args, cmdCtx) => {
          const body = typeof args['body'] === 'string' ? args['body'] : (typeof args['text'] === 'string' ? args['text'] : '');
          const replyTo = typeof args['replyTo'] === 'string' ? args['replyTo'].trim() : '';
          const clientOpId = typeof args['clientOpId'] === 'string' && args['clientOpId'] ? args['clientOpId'] : cmdCtx.clientOpId;
          const target = replyTo
            ? { kind: 'thread', threadId: replyTo, shortId: replyTo.slice(0, 8) }
            : { kind: 'omni' };
          return commitFakeReply({ target, body, clientOpId });
        },
      }, pageAc.signal);
    }

    const themeSig = signal(getResolvedTheme());
    const reg = createWidgetRegistry({
      state: memState,
      theme: themeSig,
      dispatcher: wb.dispatcher,
      allowFirstParty: true,
      onError: (err, paneId, kind) => widgetErrors.push(kind + ':' + paneId + ':' + String(err)),
    });
    swarm.registerWidgets(reg, {
      getViewerUserName: () => 'jdoe',
      ...(strictEdges ? { state: memState, signal: pageAc.signal, document } : {}),
      ...(targetMode ? { view: wb.view, navigate: (next) => wb.setParams(next) } : {}),
      registerChromeWidget: () => () => {},
      registerCommand: (spec, sig) => {
        const wrapped = targetMode && spec.id === 'swarm.message.send'
          ? { ...spec, run: (args, ctx) => { sentArgs.push({ ...args }); return spec.run(args, ctx); } }
          : spec;
        return wb.dispatcher.registerCommand(null, wrapped, sig ?? new AbortController().signal);
      },
      registerOmniboxProvider: targetMode
        ? (prov) => wb.registerPlugin({ plugin: 'swarm', omniboxProviders: [prov] })
        : () => () => {},
      omniboxConfig: { enabled: targetMode },
    });

    const paramsObj = () => ({ ...wb.params.peek() });
    const handles = new Map();
    for (const kind of ['swarm.feed', 'swarm.thread']) {
      wb.registerWidget(kind, (slotHost, ctx) => {
        let mounted = null;
        const paneId = 'slot:' + kind;
        void reg.mount({
          kind,
          paneId,
          root: slotHost,
          signal: ctx.signal,
          params: paramsObj(),
        }).then((mw) => {
          if (ctx.signal.aborted) { mw.unmount(); return; }
          mounted = mw;
          handles.set(paneId, mw);
          mw.setParams(paramsObj());
        }).catch((err) => widgetErrors.push(kind + ':' + String(err)));
        return () => {
          handles.delete(paneId);
          mounted?.unmount();
          mounted = null;
        };
      });
    }
    effect(() => {
      const p = { ...wb.params.value };
      for (const mw of handles.values()) mw.setParams(p);
    });

    window.__t6342 = { wb, memState, transport, baseTransport, pageAc, swarm, commits, sentArgs, savedDrafts, widgetErrors, rejectedCommits, committedEdges };
  </script>
</body>
</html>`;
}

class CdpSession {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<
    number,
    {res: (v: unknown) => void; rej: (e: Error) => void}
  >();
  private listeners = new Map<
    string,
    Array<(p: Record<string, unknown>) => void>
  >();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: unknown;
        error?: {message?: string};
      };
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
        else p.res(msg.result);
      } else if (msg.method) {
        for (const fn of this.listeners.get(msg.method) ?? []) {
          fn(msg.params ?? {});
        }
      }
    });
  }

  static async connect(url: string): Promise<CdpSession> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), {once: true});
      ws.addEventListener(
        'error',
        () => rej(new Error(`WebSocket error: ${url}`)),
        {once: true},
      );
    });
    return new CdpSession(ws);
  }

  on(method: string, fn: (p: Record<string, unknown>) => void): void {
    const arr = this.listeners.get(method) ?? [];
    arr.push(fn);
    this.listeners.set(method, arr);
  }

  send<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
  ): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, {res: res as (v: unknown) => void, rej});
      this.ws.send(JSON.stringify({id, method, params}));
    });
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const out = await this.send<{
      result?: {value?: T};
      exceptionDetails?: {text?: string; exception?: {description?: string}};
    }>('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (out.exceptionDetails) {
      throw new Error(
        out.exceptionDetails.exception?.description ??
          out.exceptionDetails.text ??
          'eval failed',
      );
    }
    return out.result?.value as T;
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }
}

async function waitFrames(cdp: CdpSession, count = 4): Promise<void> {
  await cdp.eval(
    `new Promise((r) => { let k = ${count}; const s = () => (--k <= 0 ? r() : requestAnimationFrame(s)); requestAnimationFrame(s); })`,
  );
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  coarse: boolean,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: coarse,
  });
  await cdp.send(
    'Emulation.setTouchEmulationEnabled',
    coarse ? {enabled: true, maxTouchPoints: 5} : {enabled: false},
  );
  await cdp.send('Emulation.setEmulatedMedia', {
    features: [
      {name: 'pointer', value: coarse ? 'coarse' : 'fine'},
      {name: 'any-pointer', value: coarse ? 'coarse' : 'fine'},
      {name: 'hover', value: coarse ? 'none' : 'hover'},
    ],
  });
  await cdp.eval('window.dispatchEvent(new Event("resize"))');
  await waitFrames(cdp, 5);
}

async function maybeShot(cdp: CdpSession, name: string): Promise<void> {
  if (!SHOTS_DIR) return;
  mkdirSync(SHOTS_DIR, {recursive: true});
  const {data} = await cdp.send<{data: string}>('Page.captureScreenshot', {
    format: 'png',
  });
  writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(data, 'base64'));
}

async function sendKey(
  cdp: CdpSession,
  key: string,
  code: string,
  vk: number,
): Promise<void> {
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'rawKeyDown',
    key,
    code,
    windowsVirtualKeyCode: vk,
    nativeVirtualKeyCode: vk,
  });
  await cdp.send('Input.dispatchKeyEvent', {
    type: 'keyUp',
    key,
    code,
    windowsVirtualKeyCode: vk,
    nativeVirtualKeyCode: vk,
  });
}

interface OverlayCheck {
  readonly threadParam: string;
  readonly target: {readonly kind: string; readonly threadId?: string};
  readonly paneVisible: boolean;
  readonly paneWidth: number;
  readonly threadOpenAttr: string | null;
  readonly activeIsOmniboxInput: boolean;
  readonly activeTag: string;
  readonly popupOpen: boolean;
  readonly openPopovers: number;
  readonly openDialogs: number;
  readonly ariaModals: readonly string[];
  readonly windowScrollY: number;
}

async function inspectFocusAndOverlays(cdp: CdpSession): Promise<OverlayCheck> {
  return cdp.eval<OverlayCheck>(`(() => {
    const { wb } = window.__t6342;
    const pane = document.getElementById('pane-chat-detail');
    const paneRect = pane ? pane.getBoundingClientRect() : { width: 0, height: 0 };
    const threadEl = pane?.querySelector('.swarm-thread') ?? null;
    const input = wb.omnibox.element.inputElement;
    const ae = document.activeElement;
    return {
      threadParam: wb.params.peek().thread,
      target: wb.omnibox.target.peek(),
      paneVisible: Boolean(pane && !pane.hidden && !pane.inert && paneRect.width > 0 && paneRect.height > 0),
      paneWidth: Math.round(paneRect.width),
      threadOpenAttr: threadEl?.getAttribute('data-open') ?? null,
      activeIsOmniboxInput: Boolean(input && ae === input),
      activeTag: ae ? ae.tagName + (ae.className ? '.' + String(ae.className).split(' ')[0] : '') : 'null',
      popupOpen: wb.omnibox.element.popupOpen,
      openPopovers: document.querySelectorAll('.imp-omnibox-popup:popover-open').length,
      openDialogs: document.querySelectorAll('dialog[open], imp-dialog[open]').length,
      ariaModals: [...document.querySelectorAll('[aria-modal="true"]')]
        .filter((el) => {
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          return r.width > 0 && r.height > 0 && cs.display !== 'none' && cs.visibility !== 'hidden';
        })
        .map((el) => el.tagName + (el.className ? '.' + String(el.className).split(' ')[0] : '')),
      windowScrollY: window.scrollY,
    };
  })()`);
}

function assertThreadFocusedNoModal(
  st: OverlayCheck,
  expectedThread: string,
  label: string,
  expectOmniboxFocused = true,
): void {
  assert.equal(st.threadParam, expectedThread, `${label}: thread param`);
  assert.equal(st.target.kind, 'thread', `${label}: omnibox target kind`);
  assert.equal(
    st.target.threadId,
    expectedThread,
    `${label}: omnibox target threadId`,
  );
  assert.equal(
    st.paneVisible,
    true,
    `${label}: #pane-chat-detail must be visible (width=${st.paneWidth})`,
  );
  assert.equal(st.threadOpenAttr, 'true', `${label}: swarm.thread data-open`);
  assert.equal(
    st.activeIsOmniboxInput,
    expectOmniboxFocused,
    expectOmniboxFocused
      ? `${label}: expected omnibox input focused, got ${st.activeTag}`
      : `${label}: expected omnibox input unfocused on mobile/coarse viewport, got ${st.activeTag}`,
  );
  assert.equal(st.popupOpen, false, `${label}: omnibox popup must stay closed`);
  assert.equal(st.openPopovers, 0, `${label}: zero open .imp-omnibox-popup`);
  assert.equal(st.openDialogs, 0, `${label}: zero open dialogs`);
  assert.deepEqual(
    st.ariaModals,
    [],
    `${label}: zero visible aria-modal="true" elements`,
  );
  assert.equal(st.windowScrollY, 0, `${label}: zero window scroll jump`);
}

describe(
  'task-6342 inline reply count & reply-to-thread omnibox focus (CDP)',
  {skip: SKIP_CDP},
  () => {
    let server: Server | null = null;
    let chrome: ChildProcess | null = null;
    let cdp: CdpSession | null = null;
    let profileDir = '';
    let origin = '';
    const errors: string[] = [];

    before(async () => {
      if (!CHROME_BIN) {
        throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
      }
      server = createServer((req, res) => {
        const url = new URL(req.url ?? '/', 'http://127.0.0.1');
        if (url.pathname === '/') {
          res.writeHead(200, {'content-type': 'text/html; charset=utf-8'});
          res.end(buildHtml(origin));
          return;
        }
        const assetPrefix = `/assets/${MANIFEST_HASH}/`;
        if (url.pathname.startsWith(assetPrefix)) {
          const fp = resolveUiAsset(url.pathname.slice(assetPrefix.length));
          if (fp) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/swarm/')) {
          const fp = resolve(
            SWARM_DIST_DIR,
            url.pathname.slice('/plugin-assets/swarm/'.length),
          );
          if (fp.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(fp)) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/workbench/')) {
          const rel = url.pathname.slice('/plugin-assets/workbench/'.length);
          const base = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
          const fp = resolve(base, rel);
          if (fp.startsWith(`${base}/`) && existsSync(fp)) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            });
            res.end(readFileSync(fp));
            return;
          }
        }
        res.writeHead(404);
        res.end('not found');
      });
      await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
      origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

      const tmpRoot =
        process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
      profileDir = mkdtempSync(
        join(existsSync(tmpRoot) ? tmpRoot : tmpdir(), 'imp-6342-cdp-'),
      );
      chrome = spawn(
        CHROME_BIN,
        [
          '--headless=new',
          '--no-sandbox',
          '--disable-gpu',
          '--disable-dev-shm-usage',
          '--no-first-run',
          '--no-default-browser-check',
          '--disable-background-networking',
          // Headless Linux Chrome reports no hover-capable pointer, and CDP media emulation cannot set one.
          '--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4',
          '--remote-debugging-port=0',
          `--user-data-dir=${profileDir}`,
          'about:blank',
        ],
        {stdio: ['ignore', 'ignore', 'pipe']},
      );
      const browserWs = await new Promise<string>((res, rej) => {
        let buf = '';
        const timer = setTimeout(
          () => rej(new Error(`Chrome startup timeout: ${buf}`)),
          20_000,
        );
        chrome!.stderr!.on('data', (chunk: Buffer) => {
          buf += chunk.toString('utf8');
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
          if (m?.[1]) {
            clearTimeout(timer);
            res(m[1]);
          }
        });
        chrome!.once('exit', (code) => {
          clearTimeout(timer);
          rej(new Error(`Chrome exited (${code}): ${buf}`));
        });
      });
      const httpBase = browserWs
        .replace(/^ws:/, 'http:')
        .replace(/\/devtools\/browser\/.*$/, '');
      const targets = (await (
        await fetch(`${httpBase}/json/list`)
      ).json()) as Array<{type: string; webSocketDebuggerUrl?: string}>;
      const pageWs = targets.find(
        (t) => t.type === 'page' && t.webSocketDebuggerUrl,
      )?.webSocketDebuggerUrl;
      assert.ok(pageWs, 'missing Chrome page target');
      cdp = await CdpSession.connect(pageWs);
      await cdp.send('Runtime.enable');
      await cdp.send('Page.enable');
      cdp.on('Runtime.exceptionThrown', (p) => {
        const d = p['exceptionDetails'] as
          | {text?: string; exception?: {description?: string}}
          | undefined;
        errors.push(
          `exception: ${d?.exception?.description ?? d?.text ?? 'unknown'}`,
        );
      });
      cdp.on('Runtime.consoleAPICalled', (p) => {
        if (p['type'] === 'error') {
          const args =
            (p['args'] as
              | Array<{value?: unknown; description?: string}>
              | undefined) ?? [];
          errors.push(
            `console.error: ${args.map((a) => a.description ?? String(a.value)).join(' ')}`,
          );
        }
      });

      await setViewport(cdp, 851, 785, true);
      await cdp.send('Page.navigate', {url: `${origin}/`});
      const deadline = Date.now() + 15_000;
      while (Date.now() < deadline) {
        if (errors.length > 0) break;
        const ready = await cdp
          .eval<boolean>(
            'Boolean(window.__t6342 && document.querySelector(\'[data-message-id="msg-many"] .swarm-reply-bar\'))',
          )
          .catch(() => false);
        if (ready) break;
        await new Promise((r) => setTimeout(r, 50));
      }
      const mounted = await cdp.eval<boolean>(
        'Boolean(window.__t6342 && document.querySelector(\'[data-message-id="msg-many"] .swarm-reply-bar\'))',
      );
      assert.equal(
        mounted,
        true,
        `workbench + swarm.feed failed to mount; errors=${JSON.stringify(errors)}`,
      );
      await waitFrames(cdp, 4);
    });

    after(async () => {
      cdp?.close();
      try {
        await stopChromeAndCleanProfile(chrome, profileDir);
      } finally {
        if (server) await new Promise<void>((r) => server!.close(() => r()));
      }
    });

    it('renders chat-bubble button at 0 replies and single inline reply-count button at 1/128 replies with zero overflow & reduced height across all 4 viewports', async (t) => {
      const viewports = [
        {width: 375, height: 812, coarse: true, name: '375x812'},
        {width: 375, height: 812, coarse: false, name: '375x812-fine'},
        {width: 851, height: 488, coarse: true, name: '851x488'},
        {width: 851, height: 785, coarse: true, name: '851x785'},
        {width: 1440, height: 900, coarse: false, name: '1440x900'},
      ] as const;

      for (const vp of viewports) {
        await setViewport(cdp!, vp.width, vp.height, vp.coarse);
        const report = await cdp!.eval<{
          docOverflow: number;
          feedOverflow: number;
          rows: Record<
            string,
            {
              hasRepliesAttr: string | null;
              isCompact: boolean;
              hasBtn: boolean;
              hasBar: boolean;
              actionButtonCount: number;
              btnAriaLabel: string;
              barBorderStartWidth: string | null;
              barBorderStartColor: string | null;
              hasStackedChild: boolean;
              hasDeadChrome: boolean;
              barText: string;
              ariaLabel: string;
              title: string;
              tabularNums: boolean;
              actionsOpacity: string;
              actionsPointerEvents: string;
              articleHeight: number;
              articleOverflow: number;
              actionsClipRight: number;
              actionsHeight: number;
              btnRect: {
                left: number;
                right: number;
                top: number;
                bottom: number;
                width: number;
                height: number;
              } | null;
              btnHit: {width: number; height: number} | null;
              barRect: {
                left: number;
                right: number;
                top: number;
                bottom: number;
                width: number;
                height: number;
              } | null;
              barHit: {width: number; height: number} | null;
              overlapsHeader: boolean;
              overlapsBody: boolean;
              headerRowGap: string | null;
              headerSingleLine: boolean;
              emptyRxDisplay: string | null;
              rowActionsDisplay: string | null;
              emptyRxArticleDelta: number;
              emptyRxHeaderDelta: number;
              rxTriggerOverlapsTime: boolean;
              rxTriggerOverlapsActions: boolean;
            }
          >;
          legacyStackedOneHeight: number;
        }>(`(() => {
        const rect = (el) => {
          const r = el.getBoundingClientRect();
          return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height };
        };
        const hitRect = (el) => {
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const ps = getComputedStyle(el, '::after');
          let l = r.left, t = r.top, ri = r.right, b = r.bottom;
          if (ps && ps.content !== 'none' && ps.content !== 'normal' && ps.position === 'absolute' && ps.pointerEvents !== 'none') {
            const pw = parseFloat(ps.width), ph = parseFloat(ps.height);
            if (pw > 0 && ph > 0) {
              const bl = r.left + (parseFloat(cs.borderLeftWidth) || 0);
              const bt = r.top + (parseFloat(cs.borderTopWidth) || 0);
              let pl = bl + (parseFloat(ps.left) || 0), pt = bt + (parseFloat(ps.top) || 0);
              let pr = pl + pw, pb = pt + ph;
              let stopX = false, stopY = false;
              for (let cur = el; cur && cur !== document.documentElement && (!stopX || !stopY); cur = cur.parentElement) {
                const ocs = getComputedStyle(cur);
                if (/^(auto|scroll|overlay)$/.test(ocs.overflowX)) stopX = true;
                if (/^(auto|scroll|overlay)$/.test(ocs.overflowY)) stopY = true;
                const cr = cur.getBoundingClientRect();
                if (!stopX && /^(hidden|clip)$/.test(ocs.overflowX)) { pl = Math.max(pl, cr.left); pr = Math.min(pr, cr.right); }
                if (!stopY && /^(hidden|clip)$/.test(ocs.overflowY)) { pt = Math.max(pt, cr.top); pb = Math.min(pb, cr.bottom); }
              }
              l = Math.min(l, pl); t = Math.min(t, pt); ri = Math.max(ri, pr); b = Math.max(b, pb);
            }
          }
          return { width: ri - l, height: b - t };
        };
        const overlaps = (a, b) =>
          a.width > 0 && a.height > 0 && b.width > 0 && b.height > 0
          && a.left < b.right - 0.5 && a.right > b.left + 0.5
          && a.top < b.bottom - 0.5 && a.bottom > b.top + 0.5;
        const feedEl = document.querySelector('.swarm-feed');
        const rows = {};
        for (const id of ['msg-long-zero', 'msg-zero', 'msg-one', 'msg-compact-one', 'msg-many']) {
          const art = document.querySelector('#pane-chat [data-message-id="' + id + '"]');
          if (!art) throw new Error('missing row ' + id);
          const actions = art.querySelector('.swarm-entry-actions');
          const btn = actions.querySelector('.swarm-reply-action');
          const bar = actions.querySelector('.swarm-reply-bar');
          const acs = getComputedStyle(actions);
          const ar = rect(art);
          const actR = rect(actions);
          const head = art.querySelector('.imp-message-header');
          const body = art.querySelector('.swarm-msg-body') || art.querySelector('.imp-message-body:not([hidden])');
          const authorEl = head ? head.querySelector('.imp-message-author') : null;
          const timeEl = head ? head.querySelector('.imp-message-time') : null;
          const headR = head ? rect(head) : null;
          const headerSingleLine = !authorEl || !timeEl
            ? true
            : Math.abs((rect(authorEl).top + rect(authorEl).bottom) / 2 - (rect(timeEl).top + rect(timeEl).bottom) / 2) <= 1.5;
          const emptyRx = art.querySelector('.swarm-reactions[data-empty="true"]');
          const rowActions = art.querySelector('.swarm-row-actions');
          const rxTrig = rowActions ? rowActions.querySelector('.swarm-rx-trigger') : null;
          const rxTrigRendered = Boolean(
            rowActions && rxTrig
            && getComputedStyle(rowActions).display !== 'none'
            && getComputedStyle(rxTrig).display !== 'none'
          );
          const rxTriggerOverlapsTime = rxTrigRendered && timeEl ? overlaps(rect(rxTrig), rect(timeEl)) : false;
          const rxTriggerOverlapsActions = rxTrigRendered ? overlaps(rect(rxTrig), actR) : false;
          let emptyRxArticleDelta = 0;
          let emptyRxHeaderDelta = 0;
          if (emptyRx) {
            const prevDisplay = emptyRx.style.display;
            emptyRx.style.display = 'none';
            emptyRxArticleDelta = ar.height - art.getBoundingClientRect().height;
            emptyRxHeaderDelta = head && headR ? headR.height - head.getBoundingClientRect().height : 0;
            emptyRx.style.display = prevDisplay;
          }
          rows[id] = {
            hasRepliesAttr: art.getAttribute('data-has-replies'),
            isCompact: art.getAttribute('data-compact') === 'true',
            hasBtn: Boolean(btn),
            hasBar: Boolean(bar),
            actionButtonCount: actions.querySelectorAll(':scope > imp-button').length,
            btnAriaLabel: btn ? (btn.getAttribute('aria-label') || '') : '',
            barBorderStartWidth: bar ? getComputedStyle(bar).borderInlineStartWidth : null,
            barBorderStartColor: bar ? getComputedStyle(bar).borderInlineStartColor : null,
            hasStackedChild: Boolean(art.querySelector(':scope > .swarm-reply-bar')),
            hasDeadChrome: Boolean(art.querySelector('.swarm-reply-avatars, .swarm-reply-last')),
            barText: bar ? bar.textContent.trim() : '',
            ariaLabel: bar ? (bar.getAttribute('aria-label') || '') : '',
            title: bar ? (bar.getAttribute('title') || '') : '',
            tabularNums: bar ? getComputedStyle(bar).fontVariantNumeric.includes('tabular-nums') : false,
            actionsOpacity: acs.opacity,
            actionsPointerEvents: acs.pointerEvents,
            articleHeight: ar.height,
            articleOverflow: art.scrollWidth - art.clientWidth,
            actionsClipRight: actR.right - ar.right,
            actionsHeight: actR.height,
            btnRect: btn ? rect(btn) : null,
            btnHit: btn ? hitRect(btn) : null,
            barRect: bar ? rect(bar) : null,
            barHit: bar ? hitRect(bar) : null,
            overlapsHeader: headR ? overlaps(actR, headR) : false,
            overlapsBody: body ? overlaps(actR, rect(body)) : false,
            headerRowGap: head ? getComputedStyle(head).rowGap : null,
            headerSingleLine,
            emptyRxDisplay: emptyRx ? getComputedStyle(emptyRx).display : null,
            rowActionsDisplay: rowActions ? getComputedStyle(rowActions).display : null,
            emptyRxArticleDelta,
            emptyRxHeaderDelta,
            rxTriggerOverlapsTime,
            rxTriggerOverlapsActions,
          };
        }
        // Measure the exact height of the legacy stacked reply row (margin-block-start: 4px + reply bar).
        const oneArt = document.querySelector('#pane-chat [data-message-id="msg-one"]');
        const probe = document.createElement('div');
        probe.style.cssText = 'position:fixed;visibility:hidden;pointer-events:none;inline-size:' + oneArt.getBoundingClientRect().width + 'px;inset-block-start:0;inset-inline-start:0;';
        const legacyRow = document.createElement('article');
        legacyRow.className = 'swarm-entry';
        const imClone = document.createElement('imp-message');
        imClone.author = 'jdoe';
        imClone.timestamp = Date.UTC(2026, 11, 20, 4, 50, 0);
        imClone.body = 'Testing?';
        const legacyBar = document.createElement('button');
        legacyBar.type = 'button';
        legacyBar.textContent = '1 reply now';
        legacyBar.style.cssText = 'display:inline-flex;align-items:center;margin-block-start:4px;margin-inline-start:40px;padding:2px 8px;min-block-size:' + (${vp.coarse} ? '44px' : '24px') + ';';
        legacyRow.append(imClone, legacyBar);
        probe.appendChild(legacyRow);
        document.body.appendChild(probe);
        const legacyStackedOneHeight = legacyRow.getBoundingClientRect().height;
        probe.remove();
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          feedOverflow: feedEl ? feedEl.scrollWidth - feedEl.clientWidth : 0,
          rows,
          legacyStackedOneHeight,
        };
      })()`);

        assert.ok(
          report.docOverflow <= 0,
          `${vp.name}: document horizontal overflow ${report.docOverflow}px`,
        );
        assert.ok(
          report.feedOverflow <= 0,
          `${vp.name}: feed horizontal overflow ${report.feedOverflow}px`,
        );

        for (const zeroId of ['msg-long-zero', 'msg-zero']) {
          const r = report.rows[zeroId]!;
          assert.equal(
            r.hasRepliesAttr,
            null,
            `${vp.name} ${zeroId}: no data-has-replies`,
          );
          assert.equal(
            r.hasBtn,
            true,
            `${vp.name} ${zeroId}: 0 replies must keep chat-bubble button`,
          );
          assert.equal(
            r.btnAriaLabel,
            'Reply in thread',
            `${vp.name} ${zeroId}: chat-bubble aria-label`,
          );
          assert.equal(
            r.hasBar,
            false,
            `${vp.name} ${zeroId}: 0 replies must render no count`,
          );
          assert.equal(
            r.actionButtonCount,
            1,
            `${vp.name} ${zeroId}: exactly 1 reply control`,
          );
          assert.ok(
            r.articleOverflow <= 0,
            `${vp.name} ${zeroId}: overflow ${r.articleOverflow}px`,
          );
          assert.equal(
            r.overlapsHeader,
            false,
            `${vp.name} ${zeroId}: actions must not overlap header`,
          );
          assert.equal(
            r.overlapsBody,
            false,
            `${vp.name} ${zeroId}: actions must not overlap body`,
          );
          assert.ok(
            r.actionsHeight >= 22 && r.actionsHeight <= 26.5,
            `${vp.name} ${zeroId}: compact action pill height ${r.actionsHeight}px`,
          );
          if (vp.coarse) {
            assert.equal(
              r.actionsOpacity,
              '1',
              `${vp.name} ${zeroId}: visible on coarse pointer`,
            );
            assert.ok(
              r.btnHit!.width + 0.1 >= 44 && r.btnHit!.height + 0.1 >= 44,
              `${vp.name} ${zeroId}: 44px touch target (got ${r.btnHit!.width}x${r.btnHit!.height})`,
            );
          }
        }

        const expected: ReadonlyArray<readonly [string, string]> = [
          ['msg-one', '1 reply'],
          ['msg-compact-one', '1 reply'],
          ['msg-many', '128 replies'],
        ];
        for (const [id, label] of expected) {
          const r = report.rows[id]!;
          assert.equal(
            r.hasRepliesAttr,
            'true',
            `${vp.name} ${id}: data-has-replies`,
          );
          assert.equal(
            r.hasBtn,
            false,
            `${vp.name} ${id}: replied post must omit standalone chat-bubble button`,
          );
          assert.equal(
            r.hasBar,
            true,
            `${vp.name} ${id}: has inline reply bar`,
          );
          assert.equal(
            r.actionButtonCount,
            1,
            `${vp.name} ${id}: replies bar must be the single thread opener`,
          );
          assert.ok(
            r.barBorderStartWidth === '0px' || r.barBorderStartColor === 'rgba(0, 0, 0, 0)',
            `${vp.name} ${id}: standalone reply bar must not draw a double inline-start border (${r.barBorderStartWidth} ${r.barBorderStartColor})`,
          );
          assert.equal(
            r.hasStackedChild,
            false,
            `${vp.name} ${id}: no stacked reply row`,
          );
          assert.equal(
            r.hasDeadChrome,
            false,
            `${vp.name} ${id}: no dead avatar/last-reply row chrome`,
          );
          assert.equal(r.barText, label, `${vp.name} ${id}: exact count text`);
          assert.match(
            r.ariaLabel,
            new RegExp(`^Open thread, ${label}, from .+, last reply .+`),
            `${vp.name} ${id}: aria-label metadata`,
          );
          assert.match(
            r.title,
            new RegExp(`^${label} · from .+ · last reply .+`),
            `${vp.name} ${id}: title metadata`,
          );
          assert.equal(r.tabularNums, true, `${vp.name} ${id}: tabular-nums`);
          assert.equal(
            r.actionsOpacity,
            '1',
            `${vp.name} ${id}: always visible without hover`,
          );
          assert.equal(
            r.actionsPointerEvents,
            'auto',
            `${vp.name} ${id}: pointer-events auto`,
          );
          assert.ok(
            r.articleOverflow <= 0,
            `${vp.name} ${id}: article overflow ${r.articleOverflow}px`,
          );
          assert.ok(
            r.actionsClipRight <= 1,
            `${vp.name} ${id}: actions clipped right by ${r.actionsClipRight}px`,
          );
          assert.equal(
            r.overlapsHeader,
            false,
            `${vp.name} ${id}: actions must not overlap header`,
          );
          assert.equal(
            r.overlapsBody,
            false,
            `${vp.name} ${id}: actions must not overlap body`,
          );

          const br = r.barRect!;
          assert.equal(r.btnRect, null, `${vp.name} ${id}: no standalone chat-bubble rect`);
          assert.ok(
            r.actionsHeight >= 22 && r.actionsHeight <= 26.5 && br.height <= 24.5,
            `${vp.name} ${id}: compact reply pill ${r.actionsHeight}px (bar ${br.height}px)`,
          );
          if (vp.coarse) {
            assert.ok(
              r.barHit!.width + 0.1 >= 44 && r.barHit!.height + 0.1 >= 44,
              `${vp.name} ${id}: reply count >= 44x44 (got ${r.barHit!.width}x${r.barHit!.height})`,
            );
          }
        }

        assert.equal(
          report.rows['msg-compact-one']!.isCompact,
          true,
          `${vp.name}: msg-compact-one must render as compact row`,
        );
        assert.ok(
          Math.abs(
            report.rows['msg-compact-one']!.barRect!.right -
              report.rows['msg-one']!.barRect!.right,
          ) <= 1,
          `${vp.name}: compact and full row reply pills must share the same trailing edge`,
        );
        assert.ok(
          Math.abs(
            report.rows['msg-zero']!.btnRect!.right -
              report.rows['msg-one']!.barRect!.right,
          ) <= 1,
          `${vp.name}: 0-reply and replied row pills must share the same trailing edge`,
        );
        const oneH = report.rows['msg-one']!.articleHeight;
        const zeroH = report.rows['msg-zero']!.articleHeight;
        t.diagnostic(
          `${vp.name} (${vp.coarse ? 'coarse' : 'fine'}): 0-reply=${Math.round(zeroH)}px, inline 1-reply=${Math.round(oneH)}px, legacy stacked 1-reply=${Math.round(report.legacyStackedOneHeight)}px (saved ${Math.round(report.legacyStackedOneHeight - oneH)}px)`,
        );
        assert.ok(
          oneH < report.legacyStackedOneHeight - 10,
          `${vp.name}: expected inline 1-reply card (${oneH}px) to be measurably shorter than legacy stacked (${report.legacyStackedOneHeight}px)`,
        );
        if (vp.width >= 768) {
          assert.ok(
            Math.abs(oneH - zeroH) <= 2,
            `${vp.name}: 1-reply card (${oneH}px) should match 0-reply card (${zeroH}px) height`,
          );
        }

        for (const [id, r] of Object.entries(report.rows)) {
          assert.equal(
            r.headerSingleLine,
            true,
            `${vp.name} ${id}: unreacted header author & timestamp must stay single-line`,
          );
          assert.equal(
            r.emptyRxArticleDelta,
            0,
            `${vp.name} ${id}: unreacted reaction strip added ${r.emptyRxArticleDelta}px row height`,
          );
          assert.equal(
            r.emptyRxHeaderDelta,
            0,
            `${vp.name} ${id}: unreacted reaction strip added ${r.emptyRxHeaderDelta}px header height`,
          );
          assert.equal(
            r.rxTriggerOverlapsTime,
            false,
            `${vp.name} ${id}: reaction trigger must not overlap timestamp`,
          );
          assert.equal(
            r.rxTriggerOverlapsActions,
            false,
            `${vp.name} ${id}: reaction trigger must not overlap reply actions`,
          );
          assert.equal(
            r.emptyRxDisplay,
            'none',
            `${vp.name} ${id}: empty reaction strip stays hidden`,
          );
          assert.equal(
            r.rowActionsDisplay,
            vp.coarse ? 'none' : 'flex',
            `${vp.name} ${id}: row action toolbar display`,
          );
          if (vp.width < 768 && r.headerRowGap !== null) {
            assert.equal(
              r.headerRowGap,
              '0px',
              `${vp.name} ${id}: unreacted mobile header must keep row-gap 0px`,
            );
          }
        }

        await maybeShot(cdp!, `feed-${vp.name}`);
      }

      // Confirm reactions.css loaded in the document and non-mobile coarse-pointer touch
      // emulation also hides unreacted reaction strips (0px footprint).
      await cdp!.send('Emulation.setTouchEmulationEnabled', {
        enabled: true,
        maxTouchPoints: 5,
      });
      await waitFrames(cdp!, 2);
      const sheetAndTouch = await cdp!.eval<{
        hasReactionsCss: boolean;
        rxDisplay: string;
      }>(`(() => ({
        hasReactionsCss: Array.from(document.styleSheets).some(
          (s) => s.href && s.href.endsWith('/plugin-assets/swarm/reactions.css'),
        ),
        rxDisplay: getComputedStyle(
          document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reactions[data-empty="true"]'),
        ).display,
      }))()`);
      assert.equal(sheetAndTouch.hasReactionsCss, true, 'reactions.css must be loaded');
      assert.equal(
        sheetAndTouch.rxDisplay,
        'none',
        'coarse-pointer touch on desktop-sized viewport must hide empty reaction strip',
      );
      await cdp!.send('Emulation.setTouchEmulationEnabled', {enabled: false});
    });

    it('opens thread & focuses omnibox with zero modal/popup on click, reply-count click, switch, re-click, Enter & Space, and submits/resets cleanly', async () => {
      // 1. At 851x785 (owner feedback viewport, coarse touch): clicking Reply on 0-reply msg opens thread without auto-focusing omnibox, 0 popup/modal.
      await setViewport(cdp!, 851, 785, true);
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-action').click()`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-zero',
        '851x785 reply click (0 replies)',
        false,
      );
      await maybeShot(cdp!, 'thread-open-851x785');

      // 2. Verify Mod+Shift+P command (workbench.omnibox.focus) still opens browse popup, then switching threads via Reply closes it.
      await setViewport(cdp!, 1440, 900, false);
      await cdp!.eval(
        `window.__t6342.wb.dispatcher.dispatch('workbench.omnibox.focus')`,
      );
      await waitFrames(cdp!, 4);
      const browseOpened = await cdp!.eval<boolean>(
        'window.__t6342.wb.omnibox.element.popupOpen',
      );
      assert.equal(
        browseOpened,
        true,
        'workbench.omnibox.focus (Mod+Shift+P) must still open browse popup on empty draft',
      );

      const scrollBefore = await cdp!.eval<number>(
        `(document.querySelector('#pane-chat .imp-scroll-viewport') || document.querySelector('#pane-chat imp-scroll'))?.scrollTop ?? 0`,
      );
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').click()`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        '1440x900 switch thread with popup open',
      );
      const threadPaneActionCount = await cdp!.eval<number>(
        `document.querySelectorAll('#pane-chat-detail :is(.swarm-entry-actions, .swarm-reply-action, .swarm-reply-bar)').length`,
      );
      assert.equal(
        threadPaneActionCount,
        0,
        'thread-pane root and reply items must render zero stray reply/bubble buttons',
      );
      const scrollAfter = await cdp!.eval<number>(
        `(document.querySelector('#pane-chat .imp-scroll-viewport') || document.querySelector('#pane-chat imp-scroll'))?.scrollTop ?? 0`,
      );
      assert.ok(
        Math.abs(scrollAfter - scrollBefore) <= 1,
        `feed scrollTop drifted by ${Math.abs(scrollAfter - scrollBefore)}px`,
      );

      // 3. Re-clicking the replies pill on the ALREADY-open thread (after blur + collapsing the desktop thread pane) restores pane & refocuses omnibox.
      await cdp!.eval(`(() => {
      document.activeElement?.blur?.();
      const split = document.getElementById('chat');
      split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { sizes: [1, 0], collapsed: [1] } }));
    })()`);
      await waitFrames(cdp!, 3);
      assert.equal(
        await cdp!.eval<boolean>(
          'document.getElementById("pane-chat-detail").hidden',
        ),
        true,
        'thread pane collapsed',
      );
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').click()`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        '1440x900 re-click same thread',
      );

      // 4. Close thread via swarm.thread close button -> omnibox target resets to omni; clicking inline reply count opens + focuses omnibox.
      await cdp!.eval(
        `document.querySelector('#pane-chat-detail .swarm-thread-close, #pane-chat-detail [aria-label="Close thread"]').click()`,
      );
      await waitFrames(cdp!, 5);
      const afterClose = await inspectFocusAndOverlays(cdp!);
      assert.equal(afterClose.threadParam, '', 'thread param cleared on close');
      assert.deepEqual(
        afterClose.target,
        {kind: 'omni'},
        'omnibox target reset to omni on close',
      );
      assert.equal(
        afterClose.paneVisible,
        false,
        'thread pane hidden on close',
      );

      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').click()`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        '1440x900 inline reply-count click',
      );

      // 5. Submit a reply from the focused omnibox via real text + Enter -> posts to msg-one & updates thread + feed count (1 -> 2).
      await cdp!.send('Input.insertText', {text: 'Reply from omnibox!'});
      await waitFrames(cdp!, 2);
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFrames(cdp!, 8);
      const afterSend = await cdp!.eval<{
        commits: Array<{
          target: {kind: string; threadId?: string};
          body: string;
        }>;
        feedCountText: string;
        feedHasBubble: boolean;
        threadCountText: string;
        threadHasReplyText: boolean;
        inputValue: string;
      }>(`(() => {
      const { wb, commits } = window.__t6342;
      return {
        commits,
        feedCountText: document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar')?.textContent?.trim() ?? '',
        feedHasBubble: Boolean(document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-action')),
        threadCountText: document.querySelector('#pane-chat-detail .swarm-thread-count')?.textContent?.trim() ?? '',
        threadHasReplyText: (document.getElementById('pane-chat-detail')?.textContent ?? '').includes('Reply from omnibox!'),
        inputValue: wb.omnibox.element.value,
      };
    })()`);
      assert.equal(afterSend.commits.length, 1, 'exactly 1 reply committed');
      assert.equal(afterSend.commits[0]!.target.kind, 'thread');
      assert.equal(afterSend.commits[0]!.target.threadId, 'msg-one');
      assert.equal(afterSend.commits[0]!.body, 'Reply from omnibox!');
      assert.equal(
        afterSend.feedCountText,
        '2 replies',
        'feed inline reply count updated 1 -> 2',
      );
      assert.equal(
        afterSend.feedHasBubble,
        false,
        'replied post still omits standalone chat-bubble after 1 -> 2 update',
      );
      assert.equal(
        afterSend.threadCountText,
        '2 replies',
        'thread header reply count updated 1 -> 2',
      );
      assert.equal(
        afterSend.threadHasReplyText,
        true,
        'thread renders newly submitted reply',
      );
      assert.equal(afterSend.inputValue, '', 'omnibox cleared after submit');

      // 6. Close thread and submit a top-level message -> target is strictly omni (no stale thread binding).
      await cdp!.eval(`window.__t6342.wb.closeThread()`);
      await waitFrames(cdp!, 5);
      await cdp!.eval(`window.__t6342.wb.omnibox.focus(false)`);
      await cdp!.send('Input.insertText', {text: 'Top-level follow-up'});
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFrames(cdp!, 6);
      const secondCommit = await cdp!.eval<{
        target: {kind: string; threadId?: string};
        body: string;
      }>('window.__t6342.commits[1]');
      assert.deepEqual(secondCommit.target, {kind: 'omni'});
      assert.equal(secondCommit.body, 'Top-level follow-up');

      // 7. Keyboard activation: Enter on 0-reply .swarm-reply-action and Space/Enter on replied .swarm-reply-bar open thread & focus omnibox with zero modal.
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-action').focus()`,
      );
      await waitFrames(cdp!, 2);
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-zero',
        'keyboard Enter on Reply',
      );

      await cdp!.eval(`window.__t6342.wb.closeThread()`);
      await waitFrames(cdp!, 4);
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-compact-one"] .swarm-reply-bar').focus()`,
      );
      await waitFrames(cdp!, 2);
      await sendKey(cdp!, ' ', 'Space', 32);
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-compact-one',
        'keyboard Space on replies bar',
      );

      await cdp!.eval(`window.__t6342.wb.closeThread()`);
      await waitFrames(cdp!, 4);
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').focus()`,
      );
      await waitFrames(cdp!, 2);
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        'keyboard Enter on replies bar',
      );

      // 8. Opening via a child reply ID through swarm.feed's swarm.thread.open resolves strictly to root ID msg-one.
      await cdp!.eval(
        `window.__t6342.wb.dispatcher.dispatch('swarm.thread.open', { threadId: 'reply-1-of-one', intent: 'reply' }, { target: document.querySelector('#pane-chat .swarm-feed') })`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        'reply ID resolves to root ID',
      );

      // 9. Mobile 375x812 & 443x862: entering/leaving thread or channel views leaves omnibox unfocused (task-50),
      //    while direct tap/focus and explicit command palette continue working.
      await cdp!.eval(`window.__t6342.wb.closeThread()`);
      await setViewport(cdp!, 375, 812, true);
      await cdp!.eval(
        `document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').click()`,
      );
      await waitFrames(cdp!, 6);
      assertThreadFocusedNoModal(
        await inspectFocusAndOverlays(cdp!),
        'msg-one',
        '375x812 mobile reply click',
        false,
      );
      await maybeShot(cdp!, 'thread-open-375x812');

      await setViewport(cdp!, 443, 862, true);
      const mobileFocusCheck = await cdp!.eval<{
        afterDirectFocus: boolean;
        afterCloseThread: boolean;
        afterOpenFromFocused: boolean;
        afterBackToChannel: boolean;
        afterChannelSwitch: boolean;
        afterTabReturnToChat: boolean;
        afterDialogCloseRestore: boolean;
        afterInputDialogOpen: boolean;
        afterPaletteOpen: boolean;
        afterCompactFineOpen: boolean;
      }>(`(async () => {
        const wb = window.__t6342.wb;
        const inp = wb.omnibox.element.inputElement;
        const settle = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 20))));
        const inOmni = () => Boolean(document.activeElement && (document.activeElement === inp || document.activeElement.closest('imp-omnibox, imp-composer')));

        // Direct user focus in thread view works.
        inp.focus();
        await settle();
        const afterDirectFocus = document.activeElement === inp;

        // Closing thread back to channel blurs omnibox.
        wb.closeThread();
        await settle();
        const afterCloseThread = inOmni();

        // Opening thread while omnibox was focused blurs omnibox and skips focusOmnibox.
        inp.focus();
        wb.openThread('msg-zero', { focusOmnibox: true });
        await settle();
        const afterOpenFromFocused = inOmni();

        // Returning to channel via goBack does not restore focus to the omnibox origin.
        wb.goBack();
        await settle();
        const afterBackToChannel = inOmni();

        // Switching channels while omnibox was focused blurs omnibox.
        inp.focus();
        wb.setParams({ view: 'chat', channel: 'imp::flywheel', thread: '' });
        await settle();
        const afterChannelSwitch = inOmni();
        wb.setParams({ view: 'chat', channel: '', thread: '' });
        await settle();

        // Switching from Agents tab back to Chat while omnibox was focused blurs omnibox.
        wb.navigateView('agents');
        await settle();
        inp.focus();
        wb.navigateView('chat');
        await settle();
        const afterTabReturnToChat = inOmni();

        // Closing a modal dialog opened while omnibox was focused does not restore focus into omnibox.
        inp.focus();
        const dlg = document.createElement('imp-dialog');
        dlg.title = 'Test';
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.textContent = 'OK';
        dlg.appendChild(btn);
        document.body.appendChild(dlg);
        dlg.show();
        await settle();
        dlg.close('programmatic');
        await new Promise((r) => setTimeout(r, 350));
        const afterDialogCloseRestore = inOmni();
        dlg.remove();

        // Direct tap/open of a channel-style input dialog still focuses its input on mobile.
        const inputDlg = document.createElement('imp-dialog');
        inputDlg.title = 'New channel';
        const nameInp = document.createElement('input');
        nameInp.type = 'text';
        inputDlg.appendChild(nameInp);
        document.body.appendChild(inputDlg);
        inputDlg.show();
        await settle();
        const afterInputDialogOpen = document.activeElement === nameInp;
        inputDlg.close('programmatic');
        await new Promise((r) => setTimeout(r, 350));
        inputDlg.remove();

        // Explicit command palette (workbench.omnibox.focus) still focuses omnibox.
        await wb.dispatcher.dispatch('workbench.omnibox.focus');
        await settle();
        const afterPaletteOpen = document.activeElement === inp;
        wb.omnibox.element.closeModal();
        wb.omnibox.element.value = '';
        inp.blur();

        return {
          afterDirectFocus,
          afterCloseThread,
          afterOpenFromFocused,
          afterBackToChannel,
          afterChannelSwitch,
          afterTabReturnToChat,
          afterDialogCloseRestore,
          afterInputDialogOpen,
          afterPaletteOpen,
          afterCompactFineOpen: false,
        };
      })()`);
      // Compact <= 768px with fine pointer also suppresses auto-focus on thread open.
      await setViewport(cdp!, 768, 900, false);
      await cdp!.eval(`window.__t6342.wb.openThread('msg-one', { focusOmnibox: true })`);
      await waitFrames(cdp!, 6);
      mobileFocusCheck.afterCompactFineOpen = (await inspectFocusAndOverlays(cdp!)).activeIsOmniboxInput;
      assert.deepEqual(mobileFocusCheck, {
        afterDirectFocus: true,
        afterCloseThread: false,
        afterOpenFromFocused: false,
        afterBackToChannel: false,
        afterChannelSwitch: false,
        afterTabReturnToChat: false,
        afterDialogCloseRestore: false,
        afterInputDialogOpen: true,
        afterPaletteOpen: true,
        afterCompactFineOpen: false,
      });

      // 10. Standalone attachResponsiveChatStage drawer at 851px is non-modal (no aria-modal="true").
      const drawerState = await cdp!.eval<{
        layout: string;
        modal: boolean;
        ariaModal: string | null;
      }>(`(() => {
      const { swarm } = window.__t6342;
      const ac = new AbortController();
      const host = document.createElement('div');
      const f = document.createElement('div');
      const t = document.createElement('div');
      document.body.appendChild(host);
      const stage = swarm.attachResponsiveChatStage({ container: host, feedSlot: f, threadSlot: t, signal: ac.signal, onRequestCloseThread: () => {} });
      stage.sync('msg-one', 851);
      const d = host.querySelector('imp-drawer');
      const out = { layout: stage.layout(), modal: Boolean(d?.modal), ariaModal: d?.getAttribute('aria-modal') ?? null };
      ac.abort();
      host.remove();
      return out;
    })()`);
      assert.deepEqual(drawerState, {
        layout: 'drawer',
        modal: false,
        ariaModal: null,
      });

      // 11. Live 0 -> 1 -> 0 reply transitions (SSE commit + omnibox send): single opener toggles cleanly,
      //     sibling DOM stays preserved, focus moves cleanly with no focus trap and never steals omnibox focus,
      //     and compact replied rows keep inline agent activity directly left of `.swarm-reply-bar`.
      await cdp!.eval(`window.__t6342.wb.closeThread()`);
      await setViewport(cdp!, 1440, 900, false);
      const compactActivity = await cdp!.eval<{
        desktop: {
          hasBtn: boolean;
          statusText: string;
          statusBeforeBar: boolean;
          statusRight: number;
          barLeft: number;
          dividerVisible: boolean;
          overflow: number;
        };
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const now = Date.now();
        await transport.commit({
          storeId: 'default',
          clientOpId: 'act-compact-1',
          preconditions: [],
          ops: [{
            PutNode: {
              id: 'agent:lead',
              tags: ['actor', 'agent', 'role:lead'],
              body: {
                id: 'lead', name: 'lead', role: 'lead', heartbeat_ms: now,
                meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-compact-one', active_turn_started_ms: now },
              },
            },
          }],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 40));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const art = document.querySelector('#pane-chat [data-message-id="msg-compact-one"]');
        const status = art.querySelector('.swarm-entry-status');
        const bar = art.querySelector('.swarm-reply-bar');
        const bcs = getComputedStyle(bar);
        const sr = status.getBoundingClientRect();
        const br = bar.getBoundingClientRect();
        return {
          desktop: {
            hasBtn: Boolean(art.querySelector('.swarm-reply-action')),
            statusText: status.textContent || '',
            statusBeforeBar: status.nextElementSibling === bar,
            statusRight: sr.right,
            barLeft: br.left,
            dividerVisible: bcs.borderInlineStartWidth !== '0px' && bcs.borderInlineStartColor !== 'rgba(0, 0, 0, 0)',
            overflow: art.scrollWidth - art.clientWidth,
          },
        };
      })()`);
      assert.equal(compactActivity.desktop.hasBtn, false);
      assert.equal(compactActivity.desktop.statusText, '@lead working\u2026');
      assert.equal(compactActivity.desktop.statusBeforeBar, true, 'compact status must sit immediately before .swarm-reply-bar');
      assert.ok(compactActivity.desktop.statusRight <= compactActivity.desktop.barLeft + 0.5);
      assert.equal(compactActivity.desktop.dividerVisible, true, 'compact status + reply bar should show subtle divider');
      assert.ok(compactActivity.desktop.overflow <= 0);

      await setViewport(cdp!, 375, 812, true);
      const compactMobileOverflow = await cdp!.eval<{artOverflow: number; docOverflow: number; statusRight: number; barLeft: number}>(`(() => {
        const art = document.querySelector('#pane-chat [data-message-id="msg-compact-one"]');
        const sr = art.querySelector('.swarm-entry-status').getBoundingClientRect();
        const br = art.querySelector('.swarm-reply-bar').getBoundingClientRect();
        return {
          artOverflow: art.scrollWidth - art.clientWidth,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          statusRight: sr.right,
          barLeft: br.left,
        };
      })()`);
      assert.ok(compactMobileOverflow.artOverflow <= 0, `375x812 compact active overflow ${compactMobileOverflow.artOverflow}px`);
      assert.ok(compactMobileOverflow.docOverflow <= 0, `375x812 doc overflow ${compactMobileOverflow.docOverflow}px`);
      assert.ok(compactMobileOverflow.statusRight <= compactMobileOverflow.barLeft + 0.5);

      await setViewport(cdp!, 1440, 900, false);
      const clearedDivider = await cdp!.eval<boolean>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        await transport.commit({
          storeId: 'default',
          clientOpId: 'act-compact-clear',
          preconditions: [],
          ops: [{ DeleteNode: { id: 'agent:lead' } }],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 30));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const bcs = getComputedStyle(document.querySelector('#pane-chat [data-message-id="msg-compact-one"] .swarm-reply-bar'));
        window.__manyRef = document.querySelector('#pane-chat [data-message-id="msg-many"]');
        document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-action').focus();
        return bcs.borderInlineStartWidth === '0px' || bcs.borderInlineStartColor === 'rgba(0, 0, 0, 0)';
      })()`);
      assert.equal(clearedDivider, true, 'clearing compact status must drop the inline-start divider on .swarm-reply-bar');
      await waitFrames(cdp!, 2);

      // 0 -> 1 via live store commit while .swarm-reply-action is focused.
      const toOne = await cdp!.eval<{
        hasReplies: string | null;
        hasUnread: string | null;
        btnCount: number;
        barCount: number;
        barOrder: string[];
        textNodes: number;
        countText: string;
        unreadText: string;
        unreadIcon: string;
        focusedOnBar: boolean;
        sameSibling: boolean;
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        await transport.commit({
          storeId: 'default',
          clientOpId: 'live-0-to-1',
          preconditions: [],
          ops: [
            { PutNode: { id: 'reply-live-zero', tags: ['message'], body: { author: 'lead', text: 'Live first reply', seq: 900, created_at: Date.now(), reply_to: 'msg-zero' } } },
            { PutEdge: { src: 'reply-live-zero', kind: 'reply_to', dst: 'msg-zero' } },
          ],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 30));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const art = document.querySelector('#pane-chat [data-message-id="msg-zero"]');
        const bar = art.querySelector('.swarm-reply-bar');
        return {
          hasReplies: art.getAttribute('data-has-replies'),
          hasUnread: art.getAttribute('data-has-unread'),
          btnCount: art.querySelectorAll('.swarm-reply-action').length,
          barCount: art.querySelectorAll('.swarm-reply-bar').length,
          barOrder: bar ? [...bar.children].filter((el) => el.dataset.part !== 'overlay' && !el.hidden).map((el) => el.className) : [],
          textNodes: bar ? [...bar.childNodes].filter((n) => n.nodeType === 3).length : -1,
          countText: bar?.querySelector('.swarm-reply-count')?.textContent?.trim() ?? '',
          unreadText: bar?.querySelector('.swarm-reply-unread')?.textContent?.trim() ?? '',
          unreadIcon: bar?.querySelector('.swarm-reply-unread imp-icon')?.getAttribute('name') ?? '',
          focusedOnBar: document.activeElement === bar,
          sameSibling: document.querySelector('#pane-chat [data-message-id="msg-many"]') === window.__manyRef,
        };
      })()`);
      assert.deepEqual(toOne, {
        hasReplies: 'true',
        hasUnread: 'true',
        btnCount: 0,
        barCount: 1,
        barOrder: ['swarm-reply-unread', 'swarm-reply-count'],
        textNodes: 0,
        countText: '1 reply',
        unreadText: '1',
        unreadIcon: 'mail',
        focusedOnBar: true,
        sameSibling: true,
      });

      // Tab escapes .swarm-reply-bar cleanly (no focus trap), then refocus bar and transition 1 -> 0.
      await sendKey(cdp!, 'Tab', 'Tab', 9);
      await waitFrames(cdp!, 2);
      const escapedBar = await cdp!.eval<boolean>(
        `document.activeElement !== document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-bar')`,
      );
      assert.equal(escapedBar, true, 'Tab must move focus off .swarm-reply-bar without trapping');

      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-bar').focus()`);
      const toZero = await cdp!.eval<{
        hasReplies: string | null;
        btnCount: number;
        barCount: number;
        focusedOnBtn: boolean;
        sameSibling: boolean;
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        await transport.commit({
          storeId: 'default',
          clientOpId: 'live-1-to-0',
          preconditions: [],
          ops: [
            { DeleteEdge: { src: 'reply-live-zero', kind: 'reply_to', dst: 'msg-zero' } },
            { DeleteNode: { id: 'reply-live-zero' } },
          ],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 30));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const art = document.querySelector('#pane-chat [data-message-id="msg-zero"]');
        const btn = art.querySelector('.swarm-reply-action');
        return {
          hasReplies: art.getAttribute('data-has-replies'),
          btnCount: art.querySelectorAll('.swarm-reply-action').length,
          barCount: art.querySelectorAll('.swarm-reply-bar').length,
          focusedOnBtn: document.activeElement === btn,
          sameSibling: document.querySelector('#pane-chat [data-message-id="msg-many"]') === window.__manyRef,
        };
      })()`);
      assert.deepEqual(toZero, {
        hasReplies: null,
        btnCount: 1,
        barCount: 0,
        focusedOnBtn: true,
        sameSibling: true,
      });

      // Live SSE 0 -> 1 while composing in the omnibox does not steal focus from the omnibox.
      await cdp!.eval(`window.__t6342.wb.omnibox.focus(false)`);
      await waitFrames(cdp!, 2);
      const sseWhileComposing = await cdp!.eval<{
        btnCount: number;
        barCount: number;
        omniboxFocused: boolean;
      }>(`(async () => {
        const { transport, pageAc, wb } = window.__t6342;
        await transport.commit({
          storeId: 'default',
          clientOpId: 'live-0-to-1-composing',
          preconditions: [],
          ops: [
            { PutNode: { id: 'reply-live-zero-2', tags: ['message'], body: { author: 'lead', text: 'Incoming while typing', seq: 901, created_at: Date.now(), reply_to: 'msg-zero' } } },
            { PutEdge: { src: 'reply-live-zero-2', kind: 'reply_to', dst: 'msg-zero' } },
          ],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 30));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const art = document.querySelector('#pane-chat [data-message-id="msg-zero"]');
        return {
          btnCount: art.querySelectorAll('.swarm-reply-action').length,
          barCount: art.querySelectorAll('.swarm-reply-bar').length,
          omniboxFocused: document.activeElement === wb.omnibox.element.inputElement,
        };
      })()`);
      assert.deepEqual(sseWhileComposing, {
        btnCount: 0,
        barCount: 1,
        omniboxFocused: true,
      });

      // 0 -> 1 via omnibox send on msg-long-zero replaces the bubble with '1 reply' without focusing the feed bar
      // (omnibox intentionally blurs its input on submit).
      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-long-zero"] .swarm-reply-action').click()`);
      await waitFrames(cdp!, 5);
      await cdp!.send('Input.insertText', {text: 'First reply via omnibox'});
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFrames(cdp!, 8);
      const afterFirstOmnibox = await cdp!.eval<{
        btnCount: number;
        barCount: number;
        barText: string;
        focusedOnBar: boolean;
      }>(`(() => {
        const art = document.querySelector('#pane-chat [data-message-id="msg-long-zero"]');
        const bar = art.querySelector('.swarm-reply-bar');
        return {
          btnCount: art.querySelectorAll('.swarm-reply-action').length,
          barCount: art.querySelectorAll('.swarm-reply-bar').length,
          barText: bar?.textContent?.trim() ?? '',
          focusedOnBar: document.activeElement === bar,
        };
      })()`);
      assert.deepEqual(afterFirstOmnibox, {
        btnCount: 0,
        barCount: 1,
        barText: '1 reply',
        focusedOnBar: false,
      });

      // 12. Zero widget errors, console errors, or uncaught page exceptions.
      const widgetErrors = await cdp!.eval<string[]>(
        'window.__t6342.widgetErrors',
      );
      assert.deepEqual(
        widgetErrors,
        [],
        `widget errors: ${JSON.stringify(widgetErrors)}`,
      );
      assert.deepEqual(
        errors,
        [],
        `page/console errors: ${JSON.stringify(errors)}`,
      );
    });

    it('distinguishes unread vs. total thread replies, clears on open, meets WCAG AA, and persists across reload (task-32, task-180)', async () => {
      const waitMounted = async (): Promise<void> => {
        const deadline = Date.now() + 15_000;
        while (Date.now() < deadline) {
          const ok = await cdp!
            .eval<boolean>('Boolean(window.__t6342 && document.querySelector(\'[data-message-id="msg-many"] .swarm-reply-bar\'))')
            .catch(() => false);
          if (ok) return;
          await new Promise((r) => setTimeout(r, 50));
        }
        assert.fail(`timed out waiting for mount; errors=${JSON.stringify(errors)}`);
      };
      const settle = async (): Promise<void> => {
        await new Promise((r) => setTimeout(r, 40));
        await waitFrames(cdp!, 5);
      };

      await setViewport(cdp!, 1440, 900, false);
      await cdp!.eval('localStorage.clear()');
      await cdp!.send('Page.navigate', {url: `${origin}/?persist=1`});
      await waitMounted();
      await settle();

      // 1. First load seeds baseline without flooding historical threads as unread; capture DOM refs for preserveDom.
      const initial = await cdp!.eval<{unreadBars: number; zeroBar: boolean; hasStored: boolean}>(`(() => {
        window.__refs32 = {
          oneArt: document.querySelector('#pane-chat [data-message-id="msg-one"]'),
          oneBar: document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar'),
          manyArt: document.querySelector('#pane-chat [data-message-id="msg-many"]'),
          manyBar: document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar'),
        };
        return {
          unreadBars: document.querySelectorAll('#pane-chat [data-has-unread]').length,
          zeroBar: Boolean(document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-bar')),
          hasStored: Boolean(localStorage.getItem('imp.wb.local.v1')),
        };
      })()`);
      assert.deepEqual(initial, {unreadBars: 0, zeroBar: false, hasStored: true});

      // 2. Live arrivals (15 on msg-many, 1 other + replay + 1 own on msg-one, 1 on compact row).
      const afterLive = await cdp!.eval<{
        one: {count: string; unread: string; icon: string; aria: string; sameArt: boolean; sameBar: boolean};
        many: {count: string; unread: string; icon: string; sameArt: boolean; sameBar: boolean};
        compact: {count: string; unread: string; icon: string};
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const baseTs = Date.UTC(2026, 11, 20, 4, 30, 0);
        const ops = [];
        const push = (id, seq, author, text, ts, replyTo) => {
          ops.push({ PutNode: { id, tags: ['message'], body: { author, text, seq, created_at: ts, reply_to: replyTo } } });
          ops.push({ PutEdge: { src: id, kind: 'reply_to', dst: replyTo } });
        };
        for (let i = 129; i <= 143; i++) {
          push('reply-many-' + i, 135 + (i - 128), i % 2 === 0 ? 'worker1' : 'reviewer', 'Unread follow-up #' + i + ' with enough context to verify scrolling.', baseTs + 35 * 60_000 + i * 1_000, 'msg-many');
        }
        push('reply-2-of-one', 153, 'worker1', 'New reply on msg-one', baseTs + 36 * 60_000, 'msg-one');
        push('reply-3-of-one', 154, 'human:jdoe', 'Own reply on msg-one', baseTs + 36 * 60_000 + 1_000, 'msg-one');
        push('reply-2-of-compact', 155, 'reviewer', 'Unread reply on compact row', baseTs + 36 * 60_000 + 2_000, 'msg-compact-one');
        await transport.commit({ storeId: 'default', clientOpId: 't32-live-1', preconditions: [], ops }, pageAc.signal);
        // Replay reply-2-of-one to ensure zero double-counting.
        await transport.commit({ storeId: 'default', clientOpId: 't32-replay', preconditions: [], ops: [
          { PutNode: { id: 'reply-2-of-one', tags: ['message'], body: { author: 'worker1', text: 'New reply on msg-one', seq: 153, created_at: baseTs + 36 * 60_000, reply_to: 'msg-one' } } },
        ] }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 40));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const read = (id) => {
          const art = document.querySelector('#pane-chat [data-message-id="' + id + '"]');
          const bar = art.querySelector('.swarm-reply-bar');
          return {
            art, bar,
            count: bar.querySelector('.swarm-reply-count')?.textContent ?? '',
            unread: bar.querySelector('.swarm-reply-unread:not([hidden])')?.textContent ?? '',
            icon: bar.querySelector('.swarm-reply-unread:not([hidden]) imp-icon')?.getAttribute('name') ?? '',
            aria: bar.getAttribute('aria-label') ?? '',
          };
        };
        const o = read('msg-one'), m = read('msg-many'), c = read('msg-compact-one');
        return {
          one: { count: o.count, unread: o.unread, icon: o.icon, aria: o.aria, sameArt: o.art === window.__refs32.oneArt, sameBar: o.bar === window.__refs32.oneBar },
          many: { count: m.count, unread: m.unread, icon: m.icon, sameArt: m.art === window.__refs32.manyArt, sameBar: m.bar === window.__refs32.manyBar },
          compact: { count: c.count, unread: c.unread, icon: c.icon },
        };
      })()`);
      assert.equal(afterLive.one.count, '3 replies');
      assert.equal(afterLive.one.unread, '1');
      assert.equal(afterLive.one.icon, 'mail');
      assert.match(afterLive.one.aria, /^Open thread, 3 replies, 1 unread,/);
      assert.equal(afterLive.one.sameArt && afterLive.one.sameBar, true, 'msg-one DOM preserved');
      assert.equal(afterLive.many.count, '143 replies');
      assert.equal(afterLive.many.unread, '15');
      assert.equal(afterLive.many.icon, 'mail');
      assert.equal(afterLive.many.sameArt && afterLive.many.sameBar, true, 'msg-many DOM preserved');
      assert.deepEqual(afterLive.compact, {count: '2 replies', unread: '1', icon: 'mail'});

      // 3. Open short thread msg-one -> immediately clears to calm `3 replies` while showing `New` divider for this visit.
      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-unread').click()`);
      await settle();
      const shortOpen = await cdp!.eval<{feedUnread: boolean; feedText: string; divider: boolean; hdrUnreadHidden: boolean}>(`(() => {
        const bar = document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar');
        return {
          feedUnread: bar.hasAttribute('data-has-unread'),
          feedText: bar.textContent.trim(),
          divider: Boolean(document.querySelector('#pane-chat-detail .imp-feed-unread')),
          hdrUnreadHidden: Boolean(document.querySelector('#pane-chat-detail .swarm-thread-unread')?.hidden),
        };
      })()`);
      assert.deepEqual(shortOpen, {feedUnread: false, feedText: '3 replies', divider: true, hdrUnreadHidden: true});

      // 4. Check WCAG AA contrast in light (warm-paper) & dark (terminal-one-dark) and inspect 1440x900 + 443x862 overflow.
      const checkContrast = async (theme: string, scheme: string) => {
        return cdp!.eval<{badge: number; unreadBar: number; readBar: number}>(`(() => {
          document.documentElement.dataset.theme = ${JSON.stringify(theme)};
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          const cv = document.createElement('canvas'); cv.width = cv.height = 1;
          const ctx = cv.getContext('2d', { willReadFrequently: true });
          const lum = (css) => {
            ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = css; ctx.fillRect(0, 0, 1, 1);
            const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
            const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
            return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
          };
          const cr = (a, b) => { const x = lum(a), y = lum(b); return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05); };
          const uBar = document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar');
          const badge = uBar.querySelector('.swarm-reply-unread');
          const rBar = document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar');
          const actBg = getComputedStyle(uBar.closest('.swarm-entry-actions')).backgroundColor;
          return {
            badge: cr(getComputedStyle(badge).color, getComputedStyle(badge).backgroundColor),
            unreadBar: cr(getComputedStyle(uBar).color, actBg),
            readBar: cr(getComputedStyle(rBar).color, actBg),
          };
        })()`);
      };
      for (const [th, sc] of [['warm-paper', 'light'], ['terminal-one-dark', 'dark']] as const) {
        const c = await checkContrast(th, sc);
        assert.ok(c.badge >= 4.5 && c.unreadBar >= 4.5 && c.readBar >= 4.5, `${th}/${sc} contrast below AA: ${JSON.stringify(c)}`);
      }

      // 5. Open long unread thread msg-many -> lands on first unread with `New` divider & immediately clears `15 new` without scrolling (task-180).
      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar').click()`);
      await settle();
      const checkOverflow = () => cdp!.eval<{doc: number; clipped: string[]}>(`(() => {
        const clipped = [];
        for (const bar of document.querySelectorAll('#pane-chat .swarm-reply-bar')) {
          const art = bar.closest('article.swarm-entry');
          if (!art || art.getBoundingClientRect().width === 0) continue;
          const br = bar.getBoundingClientRect(), ar = art.getBoundingClientRect();
          if (br.right > ar.right + 1 || bar.scrollWidth > bar.clientWidth + 1) clipped.push(art.dataset.messageId);
        }
        return { doc: document.documentElement.scrollWidth - document.documentElement.clientWidth, clipped };
      })()`);
      const longOpen = await cdp!.eval<{hdrCount: string; hdrUnread: string; feedUnread: string; afterKey: string | null; divider: boolean; pinned: boolean}>(`(() => {
        const tf = document.querySelector('#pane-chat-detail imp-feed');
        return {
          hdrCount: document.querySelector('#pane-chat-detail .swarm-thread-count')?.textContent ?? '',
          hdrUnread: document.querySelector('#pane-chat-detail .swarm-thread-unread:not([hidden])')?.textContent ?? '',
          feedUnread: document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-unread:not([hidden])')?.textContent ?? '',
          afterKey: tf?.unreadAfterKey ?? null,
          divider: Boolean(document.querySelector('#pane-chat-detail .imp-feed-unread')),
          pinned: Boolean(tf?.pinned?.peek()),
        };
      })()`);
      assert.deepEqual(longOpen, {hdrCount: '143 replies', hdrUnread: '', feedUnread: '', afterKey: 'reply-many-128', divider: true, pinned: false});
      assert.deepEqual(await checkOverflow(), {doc: 0, clipped: []});
      await maybeShot(cdp!, 'unread-thread-1440x900');

      // Mobile 443x862: close without scrolling to bottom -> msg-many stays read & persisted while msg-compact-one stays unread.
      await setViewport(cdp!, 443, 862, true);
      await settle();
      assert.equal((await checkOverflow()).doc, 0);
      await maybeShot(cdp!, 'unread-thread-443x862');
      await cdp!.eval(`window.__t6342.wb.dispatcher.dispatch('swarm.thread.close')`);
      await settle();
      const afterCloseNoScroll = await cdp!.eval<{many: string; compact: string; storedSeq: number | null}>(`(() => {
        const u = (id) => document.querySelector('#pane-chat [data-message-id="' + id + '"] .swarm-reply-unread:not([hidden])')?.textContent ?? '';
        const raw = JSON.parse(localStorage.getItem('imp.wb.local.v1') || '{}');
        const tr = raw['widget:swarm.feed:swarm.thread.read'];
        return { many: u('msg-many'), compact: u('msg-compact-one'), storedSeq: tr?.t?.['msg-many']?.s ?? null };
      })()`);
      assert.deepEqual(afterCloseNoScroll, {many: '', compact: '1', storedSeq: 150});
      assert.deepEqual(await checkOverflow(), {doc: 0, clipped: []});
      await maybeShot(cdp!, 'unread-feed-443x862');

      // Back to desktop: reopen msg-many -> New divider cleared & pinned at bottom; live reply while pinned stays 0; while scrolled up -> 1 new -> clears on bottom.
      await setViewport(cdp!, 1440, 900, false);
      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar').click()`);
      await settle();
      const scrollFlow = await cdp!.eval<{
        onReopen: {hdrHidden: boolean; feedUnread: boolean; divider: boolean; afterKey: string | null; crumbMeta: string};
        afterBottom: {hdrHidden: boolean; feedUnread: boolean};
        whilePinned: {count: string; feedUnread: boolean; crumbMeta: string};
        whileScrolledUp: {hdrUnread: string; hdrUIcon: string; feedUnread: string; feedUIcon: string; crumbMeta: string; crumbMention: string};
        whileMentioned: {hdrUnread: string; hdrUIcon: string; hdrMention: string; hdrMIcon: string; hdrCmGap: number; hdrMuGap: number; crumbMeta: string; crumbMention: string};
        afterRebottom: {hdrHidden: boolean; hdrIconsKept: boolean; feedUnread: boolean; crumbMeta: string; crumbMention: string};
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const baseTs = Date.UTC(2026, 11, 20, 4, 30, 0);
        const wait = async () => { await new Promise((r) => setTimeout(r, 40)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
        const tf = document.querySelector('#pane-chat-detail imp-feed');
        const sc = tf.scrollerElement;
        const bar = () => document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar');
        const hdr = () => document.querySelector('#pane-chat-detail .swarm-thread-unread');
        const crumbMeta = () => document.querySelector('#pane-topbar [data-part="breadcrumb-meta"]')?.textContent ?? '';
        const crumbMention = () => {
          const el = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]:not([hidden])');
          return el ? (el.querySelector('imp-icon[name="at-sign"]') ? '@' : 'no-icon:') + (el.textContent ?? '') : '';
        };
        const onReopen = { hdrHidden: hdr().hidden, feedUnread: bar().hasAttribute('data-has-unread'), divider: Boolean(document.querySelector('#pane-chat-detail .imp-feed-unread')), afterKey: tf.unreadAfterKey ?? null, crumbMeta: crumbMeta() };
        for (let i = 0; i < 4; i++) { sc.scrollTop = sc.scrollHeight; sc.dispatchEvent(new Event('scroll')); await wait(); }
        const afterBottom = { hdrHidden: hdr().hidden, feedUnread: bar().hasAttribute('data-has-unread') };

        const addMany = (i, seq, extra = '') => transport.commit({ storeId: 'default', clientOpId: 't32-m-' + i, preconditions: [], ops: [
          { PutNode: { id: 'reply-many-' + i, tags: ['message'], body: { author: 'worker1', text: 'Unread follow-up #' + i + ' with enough context to verify scrolling.' + extra, seq, created_at: baseTs + 35 * 60_000 + i * 1_000, reply_to: 'msg-many' } } },
          { PutEdge: { src: 'reply-many-' + i, kind: 'reply_to', dst: 'msg-many' } },
        ] }, pageAc.signal);
        await addMany(144, 151);
        await wait();
        const whilePinned = { count: bar().querySelector('.swarm-reply-count').textContent, feedUnread: bar().hasAttribute('data-has-unread'), crumbMeta: crumbMeta() };

        sc.scrollTop = 0; sc.dispatchEvent(new Event('scroll'));
        await wait();
        await addMany(145, 152);
        await wait();
        const hdrUIc0 = hdr().querySelector('imp-icon');
        const whileScrolledUp = {
          hdrUnread: hdr().hidden ? '' : hdr().textContent,
          hdrUIcon: hdrUIc0?.getAttribute('name') ?? '',
          feedUnread: bar().querySelector('.swarm-reply-unread:not([hidden])')?.textContent ?? '',
          feedUIcon: bar().querySelector('.swarm-reply-unread:not([hidden]) imp-icon')?.getAttribute('name') ?? '',
          crumbMeta: crumbMeta(),
          crumbMention: crumbMention(),
        };

        await addMany(146, 153, ' @jdoe');
        await wait();
        const hdrM = document.querySelector('#pane-chat-detail .swarm-thread-mention:not([hidden])');
        const hdrMIc0 = hdrM?.querySelector('imp-icon') ?? null;
        const hdrC = document.querySelector('#pane-chat-detail .swarm-thread-count');
        const whileMentioned = {
          hdrUnread: hdr().hidden ? '' : hdr().textContent,
          hdrUIcon: hdr().querySelector('imp-icon')?.getAttribute('name') ?? '',
          hdrMention: hdrM?.textContent ?? '',
          hdrMIcon: hdrMIc0?.getAttribute('name') ?? '',
          hdrCmGap: hdrM && hdrC ? Math.round(hdrM.getBoundingClientRect().left - hdrC.getBoundingClientRect().right) : -1,
          hdrMuGap: hdrM ? Math.round(hdr().getBoundingClientRect().left - hdrM.getBoundingClientRect().right) : -1,
          crumbMeta: crumbMeta(),
          crumbMention: crumbMention(),
        };

        tf.jumpToLatest();
        await wait();
        const afterRebottom = {
          hdrHidden: hdr().hidden,
          hdrIconsKept: Boolean(hdrUIc0 && hdrMIc0 && hdr().querySelector('imp-icon') === hdrUIc0 && hdrM?.querySelector('imp-icon') === hdrMIc0),
          feedUnread: bar().hasAttribute('data-has-unread'),
          crumbMeta: crumbMeta(),
          crumbMention: crumbMention(),
        };
        return { onReopen, afterBottom, whilePinned, whileScrolledUp, whileMentioned, afterRebottom };
      })()`);
      assert.deepEqual(scrollFlow, {
        onReopen: {hdrHidden: true, feedUnread: false, divider: false, afterKey: null, crumbMeta: ''},
        afterBottom: {hdrHidden: true, feedUnread: false},
        whilePinned: {count: '144 replies', feedUnread: false, crumbMeta: ''},
        whileScrolledUp: {hdrUnread: '1', hdrUIcon: 'mail', feedUnread: '1', feedUIcon: 'mail', crumbMeta: '', crumbMention: ''},
        whileMentioned: {hdrUnread: '1', hdrUIcon: 'mail', hdrMention: '1', hdrMIcon: 'at-sign', hdrCmGap: 8, hdrMuGap: 8, crumbMeta: '', crumbMention: '@1'},
        afterRebottom: {hdrHidden: true, hdrIconsKept: true, feedUnread: false, crumbMeta: '', crumbMention: ''},
      });

      // 6. Full page reload persists read state for msg-one & msg-many while keeping msg-compact-one unread.
      await cdp!.send('Page.navigate', {url: `${origin}/?persist=1&extra=1`});
      await waitMounted();
      await settle();
      const reloaded = await cdp!.eval<{one: string; many: string; compact: string; widgetErrors: string[]}>(`(() => {
        const u = (id) => document.querySelector('#pane-chat [data-message-id="' + id + '"] .swarm-reply-unread:not([hidden])')?.textContent ?? '';
        return { one: u('msg-one'), many: u('msg-many'), compact: u('msg-compact-one'), widgetErrors: window.__t6342.widgetErrors };
      })()`);
      assert.deepEqual(reloaded, {one: '', many: '', compact: '1', widgetErrors: []});

      // 7. Direct ?thread= navigation marks msg-compact-one read on open and persists across reload.
      await cdp!.send('Page.navigate', {url: `${origin}/?persist=1&extra=1&thread=msg-compact-one`});
      await waitMounted();
      const threadDeadline = Date.now() + 10_000;
      while (Date.now() < threadDeadline) {
        if (await cdp!.eval<boolean>(`document.querySelector('#pane-chat-detail .swarm-thread')?.dataset?.open === 'true'`).catch(() => false)) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      await settle();
      const directOpen = await cdp!.eval<{compact: string; open: string; hdrHidden: boolean}>(`(() => ({
        compact: document.querySelector('#pane-chat [data-message-id="msg-compact-one"] .swarm-reply-unread:not([hidden])')?.textContent ?? '',
        open: document.querySelector('#pane-chat-detail .swarm-thread')?.dataset?.open ?? '',
        hdrHidden: Boolean(document.querySelector('#pane-chat-detail .swarm-thread-unread')?.hidden),
      }))()`);
      assert.deepEqual(directOpen, {compact: '', open: 'true', hdrHidden: true});
      await cdp!.send('Page.navigate', {url: `${origin}/?persist=1&extra=1`});
      await waitMounted();
      await settle();
      const compactAfterReload = await cdp!.eval<string>(`document.querySelector('#pane-chat [data-message-id="msg-compact-one"] .swarm-reply-unread:not([hidden])')?.textContent ?? ''`);
      assert.equal(compactAfterReload, '');
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
    });

    it('orders reply-bar [mention, unread, count] with topbar icon parity, preserveDom, RTL, activation & 0px overflow (task-369, task-fw-f9bdf956089ba15b)', async () => {
      errors.length = 0;
      const waitMounted = async (): Promise<void> => {
        const deadline = Date.now() + 15_000;
        while (Date.now() < deadline) {
          const ok = await cdp!
            .eval<boolean>('Boolean(window.__t6342 && document.querySelector(\'[data-message-id="msg-many"] .swarm-reply-bar\'))')
            .catch(() => false);
          if (ok) return;
          await new Promise((r) => setTimeout(r, 50));
        }
        assert.fail(`timed out waiting for mount; errors=${JSON.stringify(errors)}`);
      };
      const settle = async (): Promise<void> => {
        await new Promise((r) => setTimeout(r, 40));
        await waitFrames(cdp!, 4);
      };

      await setViewport(cdp!, 1440, 900, false);
      await cdp!.send('Page.navigate', {url: `${origin}/`});
      await waitMounted();
      await settle();

      interface PillSnap {
        tags: string[];
        text: string;
        icon: string;
        iconAriaHidden: string | null;
        missing: boolean;
        flipRtl: boolean;
        paths: number;
        iconW: number;
        iconH: number;
        iconTransform: string;
        iconBeforeCount: boolean;
        dir: string | null;
        tone: string;
        variant: string;
        fs: number;
        fvn: string;
        insetStart: number;
        h: number;
        w: number;
      }

      interface BarSnap {
        order: string[];
        textNodes: number;
        text: string;
        cText: string;
        m: PillSnap | null;
        u: PillSnap | null;
        barW: number;
        barH: number;
        hitW: number;
        hitH: number;
        cInsetStart: number;
        cInsetEnd: number;
        mcGap: number | null;
        muGap: number | null;
        ucGap: number | null;
        cH: number;
        barOv: number;
        actOv: number;
        artOv: number;
        docOv: number;
        outOfArt: boolean;
        headOverlap: boolean;
        aria: string;
        title: string;
      }

      const measureMatrix = (dir: 'ltr' | 'rtl', id: string) => cdp!.eval<{
        s0: BarSnap; sU: BarSnap; s1: BarSnap; s14: BarSnap; s99: BarSnap; s99Both: BarSnap; sUAfter: BarSnap; sBack: BarSnap;
        sameCount: boolean; sameM: boolean; sameU: boolean; sameMIc: boolean; sameUIc: boolean;
        growCls: number; clearCls: number;
      }>(`(async () => {
        const { updateReplyBarEl } = await import('@plugin/swarm/mentions.js');
        const html = document.documentElement;
        html.dir = ${JSON.stringify(dir)};
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await raf2();
        const art = document.querySelector('#pane-chat [data-message-id=${JSON.stringify(id)}]');
        const bar = art.querySelector('.swarm-reply-bar');
        const actions = art.querySelector('.swarm-entry-actions');
        const head = art.querySelector('.imp-message-header');
        const now = Date.UTC(2026, 11, 20, 5, 0, 0);
        const rtl = ${JSON.stringify(dir)} === 'rtl';
        const readPill = (el, br) => {
          if (!el) return null;
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const ic = el.children[0];
          const cnt = el.children[1];
          const svg = ic?.tagName === 'IMP-ICON' ? ic.querySelector('svg') : null;
          const sr = svg?.getBoundingClientRect();
          const cntR = cnt?.getBoundingClientRect();
          return {
            tags: [...el.children].map((ch) => ch.tagName),
            text: el.textContent || '',
            icon: ic?.tagName === 'IMP-ICON' ? (ic.getAttribute('name') || '') : '',
            iconAriaHidden: ic?.tagName === 'IMP-ICON' ? ic.getAttribute('aria-hidden') : null,
            missing: Boolean(ic?.hasAttribute('data-missing')),
            flipRtl: Boolean(ic?.hasAttribute('data-flip-rtl')),
            paths: svg ? svg.querySelectorAll('path').length : 0,
            iconW: sr ? sr.width : 0,
            iconH: sr ? sr.height : 0,
            iconTransform: svg ? getComputedStyle(svg).transform : '',
            iconBeforeCount: Boolean(sr && cntR && sr.right <= cntR.left + 0.5),
            dir: el.getAttribute('dir'),
            tone: el.dataset.tone || el.tone || '',
            variant: el.dataset.variant || el.variant || '',
            fs: parseFloat(cs.fontSize) || 0,
            fvn: cs.fontVariantNumeric,
            insetStart: rtl ? br.right - r.right : r.left - br.left,
            h: r.height,
            w: r.width,
          };
        };
        const gapBetween = (a, b) => (a && b ? (rtl ? a.left - b.right : b.left - a.right) : null);
        const snap = () => {
          const m = bar.querySelector(':scope > .swarm-reply-mention:not([hidden])');
          const c = bar.querySelector(':scope > .swarm-reply-count');
          const u = bar.querySelector(':scope > .swarm-reply-unread:not([hidden])');
          const br = bar.getBoundingClientRect(), ar = art.getBoundingClientRect(), cr = c.getBoundingClientRect();
          const actR = actions.getBoundingClientRect();
          const hr = head ? head.getBoundingClientRect() : null;
          const mr = m ? m.getBoundingClientRect() : null;
          const ur = u ? u.getBoundingClientRect() : null;
          const headOverlap = Boolean(
            hr && hr.width > 0 && hr.bottom > actR.top + 0.5 && hr.top < actR.bottom - 0.5
            && hr.right > actR.left + 0.5 && hr.left < actR.right - 0.5,
          );
          const ps = getComputedStyle(bar, '::after');
          const actClipped = /^(hidden|clip)$/.test(getComputedStyle(actions).overflowY);
          const hasSlop = !actClipped && ps.content !== 'none' && ps.content !== 'normal' && ps.position === 'absolute';
          const hitW = Math.max(br.width, hasSlop ? (parseFloat(ps.width) || 0) : 0);
          const hitH = Math.max(br.height, hasSlop ? (parseFloat(ps.height) || 0) : 0);
          return {
            order: [...bar.children].filter((el) => el.dataset.part !== 'overlay' && !el.hidden).map((el) => el.className),
            textNodes: [...bar.childNodes].filter((n) => n.nodeType === 3).length,
            text: (bar.textContent || '').trim(),
            cText: c.textContent || '',
            m: readPill(m, br),
            u: readPill(u, br),
            barW: br.width,
            barH: br.height,
            hitW,
            hitH,
            cInsetStart: rtl ? br.right - cr.right : cr.left - br.left,
            cInsetEnd: rtl ? cr.left - br.left : br.right - cr.right,
            mcGap: gapBetween(mr, cr),
            muGap: gapBetween(mr, ur),
            ucGap: gapBetween(ur, cr),
            cH: cr.height,
            barOv: bar.scrollWidth - bar.clientWidth,
            actOv: actions.scrollWidth - actions.clientWidth,
            artOv: art.scrollWidth - art.clientWidth,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            outOfArt: br.right > ar.right + 1 || br.left < ar.left - 1,
            headOverlap,
            aria: bar.getAttribute('aria-label') || '',
            title: bar.title || '',
          };
        };
        const apply = async (rc, u, m) => {
          updateReplyBarEl(art, bar, { replyCount: rc, replyAuthors: ['lead'], lastReplyAt: null }, u, now, m);
          await raf2();
          return snap();
        };
        const c0 = bar.querySelector(':scope > .swarm-reply-count');
        const s0 = await apply(3, 0, 0);
        let cls = 0;
        const po = new PerformanceObserver((list) => {
          for (const e of list.getEntries()) if (!e.hadRecentInput) cls += e.value;
        });
        po.observe({ type: 'layout-shift', buffered: false });
        const flushCls = () => {
          for (const e of po.takeRecords()) if (!e.hadRecentInput) cls += e.value;
          const v = cls; cls = 0; return v;
        };
        const sU = await apply(3, 1, 0);
        const u0 = bar.querySelector(':scope > .swarm-reply-unread');
        const uIc0 = u0?.querySelector('imp-icon') ?? null;
        const s1 = await apply(3, 1, 1);
        const m0 = bar.querySelector(':scope > .swarm-reply-mention');
        const mIc0 = m0?.querySelector('imp-icon') ?? null;
        const s14 = await apply(14, 6, 4);
        const s99 = await apply(120, 120, 100);
        const s99Both = await apply(200, 200, 100);
        const growCls = flushCls();
        const sUAfter = await apply(3, 2, 0);
        const sBack = await apply(3, 0, 0);
        const clearCls = flushCls();
        po.disconnect();
        return {
          s0, sU, s1, s14, s99, s99Both, sUAfter, sBack,
          sameCount: bar.querySelector(':scope > .swarm-reply-count') === c0,
          sameM: bar.querySelector(':scope > .swarm-reply-mention') === m0,
          sameU: bar.querySelector(':scope > .swarm-reply-unread') === u0,
          sameMIc: Boolean(mIc0 && m0?.querySelector('imp-icon') === mIc0),
          sameUIc: Boolean(uIc0 && u0?.querySelector('imp-icon') === uIc0),
          growCls, clearCls,
        };
      })()`);

      const assertPill = (
        p: PillSnap | null,
        icon: 'at-sign' | 'mail',
        text: string,
        tone: 'warn' | 'accent',
        variant: 'solid' | 'soft',
        label: string,
      ) => {
        assert.ok(p, `${label}: pill visible`);
        assert.deepEqual(p.tags, ['IMP-ICON', 'SPAN'], `${label}: anatomy`);
        assert.equal(p.icon, icon, `${label}: icon`);
        assert.equal(p.iconAriaHidden, 'true', `${label}: icon aria-hidden`);
        assert.ok(!p.missing && !p.flipRtl && p.paths >= 2, `${label}: glyph ${JSON.stringify(p)}`);
        assert.ok(Math.abs(p.iconW - 12) <= 0.5 && Math.abs(p.iconH - 12) <= 0.5, `${label}: 12px icon ${p.iconW}x${p.iconH}`);
        assert.equal(p.iconTransform, 'none', `${label}: icon upright`);
        assert.equal(p.iconBeforeCount, true, `${label}: icon precedes count`);
        assert.equal(p.dir, 'ltr', `${label}: dir=ltr`);
        assert.equal(p.tone, tone, `${label}: tone`);
        assert.equal(p.variant, variant, `${label}: variant`);
        assert.equal(p.text, text, `${label}: numeric text`);
        assert.ok(p.fs >= 11, `${label}: font floor ${p.fs}`);
        assert.ok(p.fvn.includes('tabular-nums'), `${label}: tabular-nums (${p.fvn})`);
        assert.ok(p.h <= 22, `${label}: single-line height ${p.h}`);
      };

      const assertMatrix = (tag: string, coarse: boolean, r: Awaited<ReturnType<typeof measureMatrix>>) => {
        assert.ok(r.sameCount && r.sameM && r.sameU && r.sameMIc && r.sameUIc, `${tag}: preserveDom badge+icon identity`);
        assert.deepEqual(r.s0.order, ['swarm-reply-count'], `${tag}: s0 order`);
        assert.equal(r.s0.text, '3 replies', `${tag}: s0 text`);
        assert.deepEqual(r.sU.order, ['swarm-reply-unread', 'swarm-reply-count'], `${tag}: sU order`);
        assertPill(r.sU.u, 'mail', '1', 'accent', 'soft', `${tag}/sU/u`);
        assert.equal(r.sU.cText, '3 replies', `${tag}: sU count`);
        assert.deepEqual(r.s1.order, ['swarm-reply-mention', 'swarm-reply-count'], `${tag}: s1 order`);
        assertPill(r.s1.m, 'at-sign', '1', 'warn', 'solid', `${tag}/s1/m`);
        assert.equal(r.s1.cText, '3 replies', `${tag}: s1 count`);
        assert.deepEqual(r.s14.order, ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count'], `${tag}: s14 order`);
        assertPill(r.s14.m, 'at-sign', '4', 'warn', 'solid', `${tag}/s14/m`);
        assertPill(r.s14.u, 'mail', '2', 'accent', 'soft', `${tag}/s14/u`);
        assert.equal(r.s14.cText, '14 replies', `${tag}: s14 count`);
        assert.equal(r.s14.aria, 'Open thread, 14 replies, 4 unread mentions, 2 other unread, from lead');
        assert.equal(r.s14.title, '14 replies · 4 unread mentions, 2 other unread · from lead');
        assert.deepEqual(r.s99.order, ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count'], `${tag}: s99 order`);
        assertPill(r.s99.m, 'at-sign', '99+', 'warn', 'solid', `${tag}/s99/m`);
        assertPill(r.s99.u, 'mail', '20', 'accent', 'soft', `${tag}/s99/u`);
        assert.equal(r.s99.cText, '120 replies', `${tag}: s99 count`);
        assert.deepEqual(r.s99Both.order, ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count'], `${tag}: s99Both order`);
        assertPill(r.s99Both.m, 'at-sign', '99+', 'warn', 'solid', `${tag}/s99Both/m`);
        assertPill(r.s99Both.u, 'mail', '99+', 'accent', 'soft', `${tag}/s99Both/u`);
        assert.equal(r.s99Both.cText, '200 replies', `${tag}: s99Both count`);
        assert.deepEqual(r.sUAfter.order, ['swarm-reply-unread', 'swarm-reply-count'], `${tag}: sUAfter order`);
        assertPill(r.sUAfter.u, 'mail', '2', 'accent', 'soft', `${tag}/sUAfter/u`);
        assert.deepEqual(r.sBack.order, ['swarm-reply-count'], `${tag}: sBack order`);
        assert.equal(r.sBack.text, '3 replies', `${tag}: sBack text`);
        // No phantom leading or middle gap when either or both badges are hidden.
        assert.ok(Math.abs(r.sUAfter.u!.insetStart - r.s0.cInsetStart) <= 0.5, `${tag}: hidden mention leading inset ${r.s0.cInsetStart} -> ${r.sUAfter.u!.insetStart}`);
        assert.ok(Math.abs(r.s1.m!.insetStart - r.s0.cInsetStart) <= 0.5, `${tag}: mention leading inset ${r.s0.cInsetStart} -> ${r.s1.m!.insetStart}`);
        assert.ok(Math.abs(r.sBack.cInsetStart - r.s0.cInsetStart) <= 0.5, `${tag}: leading inset ${r.s0.cInsetStart} -> ${r.sBack.cInsetStart}`);
        assert.ok(Math.abs(r.sBack.cInsetStart - r.sBack.cInsetEnd) <= 0.5, `${tag}: symmetric inset ${r.sBack.cInsetStart} vs ${r.sBack.cInsetEnd}`);
        assert.ok(Math.abs(r.sBack.barW - r.s0.barW) <= 0.5, `${tag}: bar width ${r.s0.barW} -> ${r.sBack.barW}`);
        assert.ok(r.sU.ucGap !== null && r.sU.ucGap >= 7.5 && r.sU.ucGap <= 8.5, `${tag}/sU: unread->count gap=${r.sU.ucGap}`);
        assert.ok(r.sUAfter.ucGap !== null && r.sUAfter.ucGap >= 7.5 && r.sUAfter.ucGap <= 8.5, `${tag}/sUAfter: unread->count gap=${r.sUAfter.ucGap}`);
        assert.ok(r.s1.mcGap !== null && r.s1.mcGap >= 7.5 && r.s1.mcGap <= 8.5, `${tag}/s1: mention->count gap=${r.s1.mcGap}`);
        for (const [k, s] of [['s14', r.s14], ['s99', r.s99], ['s99Both', r.s99Both]] as const) {
          assert.ok(s.muGap !== null && s.muGap >= 7.5 && s.muGap <= 8.5, `${tag}/${k}: mention->unread gap=${s.muGap}`);
          assert.ok(s.ucGap !== null && s.ucGap >= 7.5 && s.ucGap <= 8.5, `${tag}/${k}: unread->count gap=${s.ucGap}`);
        }
        for (const [k, s] of [
          ['s0', r.s0], ['sU', r.sU], ['s1', r.s1], ['s14', r.s14],
          ['s99', r.s99], ['s99Both', r.s99Both], ['sUAfter', r.sUAfter], ['sBack', r.sBack],
        ] as const) {
          assert.equal(s.textNodes, 0, `${tag}/${k}: zero spacer text nodes`);
          assert.ok(Math.abs(s.barH - r.s0.barH) <= 0.5, `${tag}/${k}: 0px vertical inflation (${r.s0.barH} -> ${s.barH})`);
          assert.ok(s.cH <= 22, `${tag}/${k}: single-line count height c=${s.cH}`);
          assert.ok(
            s.barOv <= 0 && s.actOv <= 0 && s.artOv <= 0 && s.docOv <= 0 && !s.outOfArt && !s.headOverlap,
            `${tag}/${k}: overflow ${JSON.stringify({barOv: s.barOv, actOv: s.actOv, artOv: s.artOv, docOv: s.docOv, outOfArt: s.outOfArt, headOverlap: s.headOverlap, barW: s.barW})}`,
          );
          assert.ok(s.barH >= 22 && s.barH <= 24.5, `${tag}/${k}: compact bar height ${s.barH}`);
          if (coarse) assert.ok(s.hitH + 0.1 >= 44 && s.hitW + 0.1 >= 44, `${tag}/${k}: coarse hit target ${s.hitW}x${s.hitH}`);
        }
        assert.ok(r.growCls <= 0.01, `${tag}: grow CLS ${r.growCls} > 0.01`);
        assert.ok(r.clearCls <= 0.01, `${tag}: clear CLS ${r.clearCls} > 0.01`);
      };

      const stageShowcase = (dir: 'ltr' | 'rtl') => cdp!.eval(`(async () => {
        const { updateReplyBarEl } = await import('@plugin/swarm/mentions.js');
        document.documentElement.dir = ${JSON.stringify(dir)};
        const now = Date.UTC(2026, 11, 20, 5, 0, 0);
        for (const [id, rc, u, m] of [['msg-compact-one', 3, 1, 0], ['msg-one', 9, 5, 4], ['msg-many', 200, 200, 100]]) {
          const art = document.querySelector('#pane-chat [data-message-id="' + id + '"]');
          updateReplyBarEl(art, art.querySelector('.swarm-reply-bar'), { replyCount: rc, replyAuthors: ['lead'], lastReplyAt: null }, u, now, m);
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);

      for (const [w, h, coarse] of [[1440, 900, false], [1024, 768, false], [443, 862, true], [443, 511, true], [375, 812, true]] as const) {
        await setViewport(cdp!, w, h, coarse);
        await settle();
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const id of ['msg-one', 'msg-compact-one'] as const) {
            assertMatrix(`${w}x${h}/${dir}/${id}`, coarse, await measureMatrix(dir, id));
          }
        }
        await stageShowcase('ltr');
        const manyCheck = await cdp!.eval<{artOv: number; barOv: number; actOv: number; headOverlap: boolean}>(`(() => {
          const art = document.querySelector('#pane-chat [data-message-id="msg-many"]');
          const bar = art.querySelector('.swarm-reply-bar');
          const actEl = art.querySelector('.swarm-entry-actions');
          const act = actEl.getBoundingClientRect();
          const head = art.querySelector('.imp-message-header').getBoundingClientRect();
          return { artOv: art.scrollWidth - art.clientWidth, barOv: bar.scrollWidth - bar.clientWidth, actOv: actEl.scrollWidth - actEl.clientWidth, headOverlap: head.right > act.left + 0.5 };
        })()`);
        assert.deepEqual(manyCheck, {artOv: 0, barOv: 0, actOv: 0, headOverlap: false}, `${w}x${h}: msg-many [at-sign 99+] [mail 99+] 200 replies`);
        await maybeShot(cdp!, `task369-reply-${w}x${h}`);
        if (w === 443 && h === 511) {
          await cdp!.eval(`(() => { const el = document.documentElement; el.dataset.theme = 'terminal-one-dark'; el.dataset.scheme = 'dark'; el.style.colorScheme = 'dark'; document.querySelector('#pane-chat [data-message-id="msg-one"]')?.scrollIntoView({ block: 'start' }); })()`);
          await waitFrames(cdp!, 2);
          await maybeShot(cdp!, 'task-fw-f9bdf956-443x511-dark');
        }
        if (w === 1440) {
          await stageShowcase('rtl');
          await maybeShot(cdp!, 'task369-reply-rtl-1440x900');
        }
      }

      // Dark/light WCAG AA contrast + icon stroke parity and forced-colors visibility on both reply-bar badges.
      const themeAudit = await cdp!.eval<Array<{mode: string; cls: string; cr: number; strokeMatch: boolean}>>(`(() => {
        const html = document.documentElement;
        const prev = [html.dataset.theme, html.dataset.scheme, html.style.colorScheme];
        const ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d', { willReadFrequently: true });
        const lum = (c, base) => {
          ctx.clearRect(0, 0, 1, 1);
          if (base) { ctx.fillStyle = base; ctx.fillRect(0, 0, 1, 1); }
          ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
          const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
          const f = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
          return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
        };
        const bar = document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar');
        const out = [];
        for (const [th, sc] of [['warm-paper', 'light'], ['terminal-one-dark', 'dark']]) {
          html.dataset.theme = th; html.dataset.scheme = sc; html.style.colorScheme = sc;
          const actBg = getComputedStyle(bar.closest('.swarm-entry-actions')).backgroundColor;
          for (const cls of ['swarm-reply-mention', 'swarm-reply-unread']) {
            const pill = bar.querySelector('.' + cls);
            const ps = getComputedStyle(pill);
            const svg = pill.querySelector('imp-icon svg');
            const bgL = lum(ps.backgroundColor, actBg);
            const fgL = lum(ps.color, ps.backgroundColor);
            out.push({
              mode: th + '/' + sc,
              cls,
              cr: (Math.max(fgL, bgL) + 0.05) / (Math.min(fgL, bgL) + 0.05),
              strokeMatch: Boolean(svg && getComputedStyle(svg).stroke === ps.color),
            });
          }
        }
        if (prev[0] === undefined) delete html.dataset.theme; else html.dataset.theme = prev[0];
        if (prev[1] === undefined) delete html.dataset.scheme; else html.dataset.scheme = prev[1];
        html.style.colorScheme = prev[2] ?? '';
        return out;
      })()`);
      for (const item of themeAudit) {
        assert.ok(item.cr >= 4.5 && item.strokeMatch, `reply badge contrast/stroke: ${JSON.stringify(item)}`);
      }
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'pointer', value: 'coarse'},
          {name: 'any-pointer', value: 'coarse'},
          {name: 'hover', value: 'none'},
          {name: 'forced-colors', value: 'active'},
        ],
      });
      await waitFrames(cdp!, 2);
      const fcAudit = await cdp!.eval<Array<{cls: string; borderW: number; borderVis: boolean; strokeMatch: boolean}>>(`
        ['swarm-reply-mention', 'swarm-reply-unread'].map((cls) => {
          const pill = document.querySelector('#pane-chat [data-message-id="msg-one"] .' + cls);
          const ps = getComputedStyle(pill);
          const svg = pill.querySelector('imp-icon svg');
          return {
            cls,
            borderW: parseFloat(ps.borderTopWidth) || 0,
            borderVis: ps.borderTopColor !== 'rgba(0, 0, 0, 0)',
            strokeMatch: Boolean(svg && getComputedStyle(svg).stroke === ps.color),
          };
        })
      `);
      await setViewport(cdp!, 375, 812, true);
      for (const item of fcAudit) {
        assert.ok(item.borderW >= 1 && item.borderVis && item.strokeMatch, `forced-colors reply badge: ${JSON.stringify(item)}`);
      }

      // Sibling .swarm-entry-status keeps visible divider + clear padding before @M with 0px overflow at 375x812.
      const statusGap = await cdp!.eval<{gap: number; divider: boolean; artOv: number; actOv: number; docOv: number}>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const { updateReplyBarEl } = await import('@plugin/swarm/mentions.js');
        document.documentElement.dir = 'ltr';
        const now = Date.now();
        await transport.commit({
          storeId: 'default', clientOpId: 't369-status', preconditions: [],
          ops: [{ PutNode: { id: 'agent:lead', tags: ['agent'], body: {
            id: 'lead', name: 'lead', role: 'lead', heartbeat_ms: now,
            meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-compact-one', active_turn_started_ms: now },
          } } }],
        }, pageAc.signal);
        await new Promise((r) => setTimeout(r, 40));
        const art = document.querySelector('#pane-chat [data-message-id="msg-compact-one"]');
        const bar = art.querySelector('.swarm-reply-bar');
        updateReplyBarEl(art, bar, { replyCount: 14, replyAuthors: ['lead'], lastReplyAt: null }, 6, now, 4);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const st = art.querySelector('.swarm-entry-status');
        const m = bar.querySelector('.swarm-reply-mention');
        const act = art.querySelector('.swarm-entry-actions');
        const bcs = getComputedStyle(bar);
        return {
          gap: m.getBoundingClientRect().left - st.getBoundingClientRect().right,
          divider: bcs.borderInlineStartWidth !== '0px' && bcs.borderInlineStartColor !== 'rgba(0, 0, 0, 0)',
          artOv: art.scrollWidth - art.clientWidth,
          actOv: act.scrollWidth - act.clientWidth,
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);
      assert.ok(statusGap.gap >= 8 && statusGap.divider, `status->@M gap/divider: ${JSON.stringify(statusGap)}`);
      assert.ok(statusGap.artOv <= 0 && statusGap.actOv <= 0 && statusGap.docOv <= 0, `status overflow: ${JSON.stringify(statusGap)}`);

      // Live SSE 0 -> mail 1 -> at-sign 4 + mail 2 -> 0 + clicking badges/icons/count and Enter/Space all open msg-one identically.
      await setViewport(cdp!, 1440, 900, false);
      await cdp!.send('Page.navigate', {url: `${origin}/`});
      await waitMounted();
      await settle();
      const liveSse = await cdp!.eval<{
        order1: string[]; tokens1: string[]; order4: string[]; tokens4: string[];
        topIcons: string[]; replyIcons: string[];
        sameArt: boolean; sameBar: boolean; sameCount: boolean; sameU: boolean; sameUIc: boolean;
      }>(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const baseTs = Date.UTC(2026, 11, 20, 6, 0, 0);
        const wait = async () => { await new Promise((r) => setTimeout(r, 40)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
        const art0 = document.querySelector('#pane-chat [data-message-id="msg-one"]');
        const bar0 = art0.querySelector('.swarm-reply-bar');
        const c0 = bar0.querySelector(':scope > .swarm-reply-count');
        const push = (id, seq, author, text) => ([
          { PutNode: { id, tags: ['message'], body: { author, text, seq, created_at: baseTs + seq * 1000, reply_to: 'msg-one' } } },
          { PutEdge: { src: id, kind: 'replies_to', dst: 'msg-one' } },
        ]);
        await transport.commit({ storeId: 'default', clientOpId: 't369-sse-1', preconditions: [], ops: [
          ...push('t369-r2', 201, 'human:jdoe', 'Own note'),
          ...push('t369-r3', 202, 'reviewer', 'FYI 1'),
        ] }, pageAc.signal);
        await wait();
        const u0 = bar0.querySelector(':scope > .swarm-reply-unread');
        const uIc0 = u0?.querySelector('imp-icon') ?? null;
        const visEls = () => [...bar0.children].filter((el) => el.dataset.part !== 'overlay' && !el.hidden);
        const vis = () => visEls().map((el) => el.className);
        const tokens = () => visEls().map((el) => {
          const ic = el.querySelector('imp-icon')?.getAttribute('name');
          return ic ? ic + ':' + (el.textContent || '') : (el.textContent || '');
        });
        const order1 = vis(), tokens1 = tokens();
        await transport.commit({ storeId: 'default', clientOpId: 't369-sse-2', preconditions: [], ops: [
          ...push('t369-r4', 203, 'worker1', 'Ping 1 @jdoe'),
          ...push('t369-r5', 204, 'worker1', 'Ping 2 @jdoe'),
          ...push('t369-r6', 205, 'worker1', 'Ping 3 @jdoe'),
          ...push('t369-r7', 206, 'worker1', 'Ping 4 @jdoe'),
          ...push('t369-r8', 207, 'reviewer', 'FYI 2'),
          ...push('t369-r9', 208, 'human:jdoe', 'Own 2'),
          ...push('t369-r10', 209, 'human:jdoe', 'Own 3'),
          ...push('t369-r11', 210, 'human:jdoe', 'Own 4'),
          ...push('t369-r12', 211, 'human:jdoe', 'Own 5'),
          ...push('t369-r13', 212, 'human:jdoe', 'Own 6'),
          ...push('t369-r14', 213, 'human:jdoe', 'Own 7'),
        ] }, pageAc.signal);
        await wait();
        const art1 = document.querySelector('#pane-chat [data-message-id="msg-one"]');
        const bar1 = art1.querySelector('.swarm-reply-bar');
        const m0 = bar1.querySelector(':scope > .swarm-reply-mention');
        const mIc0 = m0?.querySelector('imp-icon') ?? null;
        window.__t369Refs = { m0, u0, c0, mIc0, uIc0 };
        const topIcons = ['breadcrumb-mention-badge', 'breadcrumb-badge'].map(
          (p) => document.querySelector('#pane-topbar [data-part="' + p + '"]:not([hidden]) imp-icon')?.getAttribute('name') ?? '',
        );
        const replyIcons = [mIc0?.getAttribute('name') ?? '', u0?.querySelector('imp-icon')?.getAttribute('name') ?? ''];
        return {
          order1, tokens1,
          order4: vis(), tokens4: tokens(),
          topIcons, replyIcons,
          sameArt: art1 === art0, sameBar: bar1 === bar0,
          sameCount: bar1.querySelector(':scope > .swarm-reply-count') === c0,
          sameU: bar1.querySelector(':scope > .swarm-reply-unread') === u0,
          sameUIc: Boolean(uIc0 && u0?.querySelector('imp-icon') === uIc0),
        };
      })()`);
      assert.deepEqual(liveSse, {
        order1: ['swarm-reply-unread', 'swarm-reply-count'],
        tokens1: ['mail:1', '3 replies'],
        order4: ['swarm-reply-mention', 'swarm-reply-unread', 'swarm-reply-count'],
        tokens4: ['at-sign:4', 'mail:2', '14 replies'],
        topIcons: ['at-sign', 'mail'],
        replyIcons: ['at-sign', 'mail'],
        sameArt: true, sameBar: true, sameCount: true, sameU: true, sameUIc: true,
      });

      // Click mention icon -> opens msg-one & clears unread/mention badges in place (preserving badge & icon DOM refs).
      await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-mention imp-icon').click()`);
      await settle();
      assertThreadFocusedNoModal(await inspectFocusAndOverlays(cdp!), 'msg-one', 'click mention icon');
      const cleared = await cdp!.eval<{mHidden: boolean; uHidden: boolean; same: boolean; text: string}>(`(() => {
        const bar = document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar');
        const { m0, u0, c0, mIc0, uIc0 } = window.__t369Refs;
        return {
          mHidden: m0.hidden, uHidden: u0.hidden,
          same: bar.querySelector('.swarm-reply-mention') === m0 && bar.querySelector('.swarm-reply-unread') === u0
            && bar.querySelector('.swarm-reply-count') === c0
            && m0.querySelector('imp-icon') === mIc0 && u0.querySelector('imp-icon') === uIc0,
          text: bar.textContent || '',
        };
      })()`);
      assert.deepEqual(cleared, {mHidden: true, uHidden: true, same: true, text: '14 replies'});

      for (const sel of ['.swarm-reply-unread', '.swarm-reply-unread imp-icon', '.swarm-reply-count'] as const) {
        await cdp!.eval(`window.__t6342.wb.dispatcher.dispatch('swarm.thread.close')`);
        await settle();
        await stageShowcase('ltr');
        await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-one"] ${sel}').click()`);
        await settle();
        assertThreadFocusedNoModal(await inspectFocusAndOverlays(cdp!), 'msg-one', `click ${sel}`);
      }
      for (const [key, code, vk] of [['Enter', 'Enter', 13], [' ', 'Space', 32]] as const) {
        await cdp!.eval(`window.__t6342.wb.dispatcher.dispatch('swarm.thread.close')`);
        await settle();
        await stageShowcase('ltr');
        await cdp!.eval(`document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar').focus()`);
        await sendKey(cdp!, key, code, vk);
        await settle();
        assertThreadFocusedNoModal(await inspectFocusAndOverlays(cdp!), 'msg-one', `key ${code}`);
      }
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
    });

    it('restores exact feed scroll on Back (nav Back, close, popstate, view switch) and pins to bottom on fresh channel entry at 443x862 & 1440x900 (task-72)', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}`);
      };
      const runForViewport = async (w: number, h: number, mobile: boolean): Promise<void> => {
        await setViewport(cdp!, w, h, mobile);
        await cdp!.send('Page.navigate', {url: `${origin}/?scroll72=1`});
        await waitUntil(
          `Boolean(window.__t6342 && document.querySelector('#pane-chat imp-feed')?.items?.length >= 40 && document.querySelector('#pane-chat [data-message-id="msg-s72-40"]'))`,
          `scroll72 mount ${w}x${h}`,
        );
        const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
          const { wb, transport, pageAc } = window.__t6342;
          const settle = async (n = 5) => {
            await new Promise((r) => setTimeout(r, 30));
            for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r));
          };
          const feed = () => document.querySelector('#pane-chat imp-feed');
          const sc = () => feed().scrollerElement;
          const dist = () => Math.max(0, sc().scrollHeight - sc().clientHeight - sc().scrollTop);
          const relOf = (id) => {
            const el = feed().querySelector('[data-key="' + id + '"]');
            return el ? el.getBoundingClientRect().top - sc().getBoundingClientRect().top : null;
          };
          const overflow = () => document.documentElement.scrollWidth - document.documentElement.clientWidth;
          await settle(6);
          const freshDist = dist();
          const freshPinned = feed().pinned.value;

          let loadCalls = 0;
          feed().hasMore = true;
          feed().onLoadOlder = async () => { loadCalls++; };
          await settle(2);

          // Scroll mid-feed to msg-s72-18 with a non-zero offset.
          feed().scrollToItem('msg-s72-18', { align: 'start' });
          await settle(3);
          sc().scrollTop += 18;
          sc().dispatchEvent(new Event('scroll'));
          await settle(3);
          const anchor0 = relOf('msg-s72-18');
          const top0 = sc().scrollTop;

          // (a) Mid-feed -> open thread -> nav Back button (with a new message arriving while open).
          feed().querySelector('[data-message-id="msg-s72-18"] .swarm-reply-bar').click();
          await settle(5);
          const baseTs = Date.UTC(2026, 11, 20, 4, 30, 0);
          await transport.commit({ storeId: 'default', clientOpId: 's72-live-mid', preconditions: [], ops: [
            { PutNode: { id: 'msg-s72-41', tags: ['message'], body: { author: 'lead', text: 'Live arrival while mid-feed in thread.', seq: 900, created_at: baseTs + 200 * 60_000 } } },
          ] }, pageAc.signal);
          await settle(4);
          feed().hasMore = true;
          document.getElementById('imp-wb-btn-back').click();
          await settle(6);
          const afterNavBack = relOf('msg-s72-18');
          const afterNavBackTop = sc().scrollTop;
          const afterNavBackUnread = feed().unreadCount.value;

          // (b) Mid-feed -> open thread -> browser popstate Back.
          feed().querySelector('[data-message-id="msg-s72-18"] .swarm-reply-bar').click();
          await settle(5);
          history.back();
          await settle(6);
          const afterPopBack = relOf('msg-s72-18');

          // (c) Mid-feed -> open thread -> thread close command (Escape / close button).
          feed().querySelector('[data-message-id="msg-s72-18"] .swarm-reply-bar').click();
          await settle(5);
          await wb.dispatcher.dispatch('swarm.thread.close');
          await settle(6);
          const afterClose = relOf('msg-s72-18');

          // (d) Chat (mid-feed) -> Settings -> Chat tab, then -> Agents -> nav Back.
          document.getElementById('imp-wb-btn-settings').click();
          await settle(5);
          document.getElementById('imp-wb-nav-chat').click();
          await settle(6);
          const afterSettingsTab = relOf('msg-s72-18');

          await wb.dispatcher.dispatch('workbench.navigate', { view: 'agents' });
          await settle(5);
          document.getElementById('imp-wb-btn-back').click();
          await settle(6);
          const afterAgentsBack = relOf('msg-s72-18');

          // (e) Mid-feed main -> switch to ops (fresh bottom) -> browser Back restores main mid-feed.
          await wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'ops', thread: '' });
          await settle(6);
          const opsFreshDist = dist();
          const opsHasLast = Boolean(feed().querySelector('[data-message-id="msg-ops-30"]'));
          history.back();
          await settle(6);
          const afterChPopBack = relOf('msg-s72-18');

          // (f) Explicit channel switch main -> ops -> main opens main fresh at bottom.
          await wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'ops', thread: '' });
          await settle(5);
          await wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: '' });
          await settle(6);
          const mainFreshSwitchDist = dist();

          // (g) Bottom-pinned -> open thread -> new message arrives -> Back stays pinned at bottom.
          feed().jumpToLatest();
          await settle(3);
          await wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-s72-18' });
          await settle(5);
          await transport.commit({ storeId: 'default', clientOpId: 's72-live-bot', preconditions: [], ops: [
            { PutNode: { id: 'msg-s72-42', tags: ['message'], body: { author: 'worker1', text: 'Live arrival while bottom-pinned in thread.', seq: 901, created_at: baseTs + 201 * 60_000 } } },
          ] }, pageAc.signal);
          await settle(4);
          document.getElementById('imp-wb-btn-back').click();
          await settle(6);
          const pinnedBackDist = dist();
          const pinnedBackFlag = feed().pinned.value;
          const pinnedHas42 = Boolean(feed().querySelector('[data-message-id="msg-s72-42"]'));

          const drift = (v) => v === null || anchor0 === null ? 9999 : Math.abs(v - anchor0);
          return {
            freshDist, freshPinned, top0, loadCalls, overflow: overflow(),
            navBackDrift: drift(afterNavBack), afterNavBackTop, afterNavBackUnread,
            popBackDrift: drift(afterPopBack),
            closeDrift: drift(afterClose),
            settingsTabDrift: drift(afterSettingsTab),
            agentsBackDrift: drift(afterAgentsBack),
            opsFreshDist, opsHasLast, chPopBackDrift: drift(afterChPopBack),
            mainFreshSwitchDist,
            pinnedBackDist, pinnedBackFlag, pinnedHas42,
            widgetErrors: window.__t6342.widgetErrors,
          };
        })()`);
        const tag = `${w}x${h}`;
        assert.ok((res['freshDist'] as number) <= 2, `${tag} freshDist=${res['freshDist']}`);
        assert.equal(res['freshPinned'], true, `${tag} freshPinned`);
        assert.ok((res['top0'] as number) > 200, `${tag} expected mid-feed scrollTop > 200, got ${res['top0']}`);
        assert.ok((res['navBackDrift'] as number) <= 1.5, `${tag} navBackDrift=${res['navBackDrift']} top=${res['afterNavBackTop']}`);
        assert.equal(res['afterNavBackUnread'], 1, `${tag} afterNavBackUnread`);
        assert.ok((res['popBackDrift'] as number) <= 1.5, `${tag} popBackDrift=${res['popBackDrift']}`);
        assert.ok((res['closeDrift'] as number) <= 1.5, `${tag} closeDrift=${res['closeDrift']}`);
        assert.ok((res['settingsTabDrift'] as number) <= 1.5, `${tag} settingsTabDrift=${res['settingsTabDrift']}`);
        assert.ok((res['agentsBackDrift'] as number) <= 1.5, `${tag} agentsBackDrift=${res['agentsBackDrift']}`);
        assert.equal(res['opsHasLast'], true, `${tag} opsHasLast`);
        assert.ok((res['opsFreshDist'] as number) <= 2, `${tag} opsFreshDist=${res['opsFreshDist']}`);
        assert.ok((res['chPopBackDrift'] as number) <= 1.5, `${tag} chPopBackDrift=${res['chPopBackDrift']}`);
        assert.ok((res['mainFreshSwitchDist'] as number) <= 2, `${tag} mainFreshSwitchDist=${res['mainFreshSwitchDist']}`);
        assert.equal(res['pinnedHas42'], true, `${tag} pinnedHas42`);
        assert.ok((res['pinnedBackDist'] as number) <= 2, `${tag} pinnedBackDist=${res['pinnedBackDist']}`);
        assert.equal(res['pinnedBackFlag'], true, `${tag} pinnedBackFlag`);
        assert.equal(res['loadCalls'], 0, `${tag} spurious loadCalls=${res['loadCalls']}`);
        assert.ok((res['overflow'] as number) <= 0, `${tag} overflow=${res['overflow']}`);
        assert.deepEqual(res['widgetErrors'], [], `${tag} widgetErrors`);

        // Direct fresh URL entry to ?channel=ops opens pinned at bottom.
        await cdp!.send('Page.navigate', {url: `${origin}/?scroll72=1&channel=ops`});
        await waitUntil(
          `Boolean(window.__t6342 && document.querySelector('#pane-chat [data-message-id="msg-ops-30"]'))`,
          `scroll72 direct ops ${tag}`,
        );
        const directOpsDist = await cdp!.eval<number>(`(async () => {
          for (let i = 0; i < 6; i++) await new Promise((r) => requestAnimationFrame(r));
          const sc = document.querySelector('#pane-chat imp-feed').scrollerElement;
          return Math.max(0, sc.scrollHeight - sc.clientHeight - sc.scrollTop);
        })()`);
        assert.ok(directOpsDist <= 2, `${tag} directOpsDist=${directOpsDist}`);
      };
      await runForViewport(443, 862, true);
      await runForViewport(1440, 900, false);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
    });

    it('[task-6622] thread replies emit canonical replies_to under live veto and drain/retry legacy IDB outbox cleanly', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}; errors=${JSON.stringify(errors)}`);
      };
      const idbName = `t6622-${Date.now()}`;
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await cdp!.send('Page.navigate', {
        url: `${origin}/?strictEdges=1&legacyIdb=${idbName}&seedLegacy=1`,
      });
      await waitUntil(
        `Boolean(window.__t6342 && document.querySelector('#pane-chat [data-message-id="msg-one"]'))`,
        'strictEdges feed booted',
      );

      const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
        const { wb, memState, rejectedCommits, committedEdges, widgetErrors } = window.__t6342;
        const settle = async (n = 4) => {
          for (let i = 0; i < n; i++) await new Promise((r) => setTimeout(r, 25));
        };
        await settle(6);

        // Seed an #ops channel root so we also test non-main channel thread reply.
        await memState.mutate({
          clientOpId: 'seed-ops-root',
          door: 'two-way',
          ops: [{
            PutNode: {
              id: 'msg-ops-root',
              tags: ['message', 'channel:ops'],
              body: { author: 'human:jdoe', body: 'Ops thread root', channel: 'ops', created_at: Date.UTC(2026, 11, 20, 5, 11, 0) },
            },
          }],
        });
        await settle(3);

        // 1. Legacy queued offline reply auto-drained as canonical replies_to (0 rejections).
        const queuedDrainedEdge = committedEdges.find((e) => e.src === 'msg-legacy-queued-1');

        // 2. Open msg-one thread: legacy failed reply shows a single Retry button (no duplicate footer Retry)
        //    and clicking Retry commits cleanly with canonical replies_to.
        document.querySelector('#pane-chat [data-message-id="msg-one"] .swarm-reply-bar, #pane-chat [data-message-id="msg-one"] .swarm-reply-action').click();
        await settle(6);
        const failEl = document.querySelector('#pane-chat-detail [data-message-id="msg-legacy-fail-1"]');
        const visibleRetryBtns = failEl
          ? [...failEl.querySelectorAll('button, imp-button')].filter((b) => {
              const txt = (b.textContent || '').trim();
              if (txt !== 'Retry') return false;
              const cs = getComputedStyle(b);
              const rect = b.getBoundingClientRect();
              return cs.display !== 'none' && cs.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
            })
          : [];
        const retryCountBefore = visibleRetryBtns.length;
        const failBarText = failEl?.querySelector('.swarm-fail-bar span')?.textContent?.trim() ?? '';
        visibleRetryBtns[0]?.click();
        await settle(6);
        const stillFailedAfterRetry = Boolean(document.querySelector('#pane-chat-detail .swarm-fail-bar'));
        const retriedVisible = (document.querySelector('#pane-chat-detail')?.textContent || '').includes('Well? lets get started');

        // Helper: type into real omnibox and submit via Enter -> swarm.message.send.
        const sendViaOmnibox = async (text) => {
          wb.omnibox.element.value = text;
          const input = wb.omnibox.element.inputElement;
          input.focus();
          await settle(2);
          input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          await settle(6);
        };

        // 3. Click Reply on top-level human message (msg-zero) and send via real omnibox -> swarm.message.send.
        document.querySelector('#pane-chat [data-message-id="msg-zero"] .swarm-reply-bar, #pane-chat [data-message-id="msg-zero"] .swarm-reply-action').click();
        await settle(5);
        await sendViaOmnibox('Human root thread reply 6622');
        const rootReplyVisible = (document.querySelector('#pane-chat-detail')?.textContent || '').includes('Human root thread reply 6622');

        // 4. Reply to agent reply (reply-1-of-one) and then to nested thread message via swarm.message.send.
        await wb.dispatcher.dispatch('swarm.message.send', {
          body: 'Reply to agent reply 6622',
          replyTo: 'reply-1-of-one',
        });
        await settle(4);
        const agentReplyEdge = committedEdges.find((e) => e.dst === 'node:reply-1-of-one' && e.kind === 'replies_to');
        await wb.dispatcher.dispatch('swarm.message.send', {
          body: 'Nested thread reply 6622',
          replyTo: agentReplyEdge?.src ?? 'missing',
        });
        await settle(4);
        const nestedReplyEdge = agentReplyEdge
          ? committedEdges.find((e) => e.dst === 'node:' + agentReplyEdge.src && e.kind === 'replies_to')
          : null;

        // 5. Reply to non-main #ops channel thread and verify capability-guarded channel:ops + replies_to.
        await wb.dispatcher.dispatch('swarm.message.send', {
          body: 'Ops channel thread reply 6622',
          replyTo: 'msg-ops-root',
          channel: 'ops',
        });
        await settle(4);
        const opsReplyEdge = committedEdges.find((e) => e.dst === 'node:msg-ops-root' && e.kind === 'replies_to');

        const anyLegacyEdge = committedEdges.filter((e) => (e.kind || '').trim().toLowerCase() === 'reply_to');
        const outboxFailed = memState.outbox.peek().filter((e) => e.status === 'failed');
        memState.dispose?.();
        return {
          queuedDrainedKind: queuedDrainedEdge?.kind ?? null,
          retryCountBefore,
          failBarText,
          stillFailedAfterRetry,
          retriedVisible,
          rootReplyVisible,
          hasAgentReplyEdge: Boolean(agentReplyEdge),
          hasNestedReplyEdge: Boolean(nestedReplyEdge),
          hasOpsReplyEdge: Boolean(opsReplyEdge),
          anyLegacyEdge,
          rejectedCommits,
          outboxFailed,
          widgetErrors,
        };
      })()`);

      assert.equal(res['queuedDrainedKind'], 'replies_to', `res=${JSON.stringify(res)}`);
      assert.equal(res['retryCountBefore'], 1, `expected exactly 1 visible Retry button: ${JSON.stringify(res)}`);
      assert.equal(
        res['failBarText'],
        "Failed · legacy edge kind 'reply_to' is retired; use canonical 'replies_to'",
        `fail bar must strip internal hook/rpc framing: ${JSON.stringify(res)}`,
      );
      assert.equal(res['stillFailedAfterRetry'], false, `res=${JSON.stringify(res)}`);
      assert.equal(res['retriedVisible'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['rootReplyVisible'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['hasAgentReplyEdge'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['hasNestedReplyEdge'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['hasOpsReplyEdge'], true, `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['anyLegacyEdge'], [], `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['rejectedCommits'], [], `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['outboxFailed'], [], `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['widgetErrors'], [], `res=${JSON.stringify(res)}`);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('[task-393] tags user-sent messages with submit-time view:<slug> across views, replies, deferred upload, offline replay, and #view:<slug> filter', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}; errors=${JSON.stringify(errors)}`);
      };
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await cdp!.send('Page.navigate', {
        url: `${origin}/?strictEdges=1&sourceView=1`,
      });
      await waitUntil(
        `Boolean(window.__t6342 && document.querySelector('#pane-chat article.swarm-entry[data-message-id="msg-zero"]'))`,
        'sourceView workbench + swarm.feed ready',
      );

      const res = await cdp!.eval<Record<string, unknown>>(`(async () => {
        const { wb, memState, baseTransport, pageAc, commits, widgetErrors, swarm } = window.__t6342;
        const settle = async (n = 4) => {
          for (let i = 0; i < n; i++) {
            await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 20)));
          }
        };
        const sendViaOmnibox = async (text) => {
          const input = wb.omnibox.element.inputElement;
          input.focus();
          wb.omnibox.element.value = text;
          input.dispatchEvent(new Event('input', { bubbles: true }));
          await settle(2);
          const sendBtn = document.querySelector('#workbench-omnibox [data-part="send"]');
          if (!sendBtn || sendBtn.disabled) {
            throw new Error('sendBtn unavailable for ' + text + ': val=' + JSON.stringify(wb.omnibox.element.value) + ' mode=' + document.querySelector('.imp-wb-omnibox')?.dataset?.composerMode + ' disabled=' + sendBtn?.disabled);
          }
          sendBtn.click();
          await settle(5);
        };
        const findByBody = (text) => {
          const items = memState.query({ kind: 'nodes', tags: ['message'] }, { signal: pageAc.signal }).peek().items;
          return items.find((n) => (n.body?.body ?? n.body?.text) === text) ?? null;
        };

        // 1. Omnibox root posts from chat, tasks, flywheel, settings, and promoted v_ops-1.
        for (const [view, text] of [
          ['chat', 'sv-from-chat'],
          ['tasks', 'sv-from-tasks'],
          ['flywheel', 'sv-from-flywheel'],
          ['settings', 'sv-from-settings'],
          ['v_ops-1', 'sv-from-vops'],
        ]) {
          wb.setParams({ view });
          await settle(3);
          await sendViaOmnibox(text);
        }

        // 2. Thread reply from chat and non-Chat send with lingering thread param (still tagged view:flywheel).
        wb.setParams({ view: 'chat', thread: 'msg-zero' });
        await settle(3);
        await sendViaOmnibox('sv-thread-chat');
        wb.setParams({ view: 'flywheel', thread: 'msg-zero' });
        await settle(3);
        await sendViaOmnibox('sv-thread-flywheel');

        // 3. Task reply via detailReplyCommandId (tasks.reply) and fallback reply.send -> commitReply.
        const taskReplies = [];
        const unregisterTasks = wb.registerPlugin({
          plugin: 'tasks',
          pageHooks: [{ id: 'tasks', detailReplyCommandId: 'tasks.reply' }],
          commands: [{
            id: 'tasks.reply',
            title: 'Reply to task',
            description: 'Test tasks.reply hook',
            category: 'Tasks',
            door: 'two-way',
            capabilities: [],
            run: (args) => { taskReplies.push(args); return { ok: true }; },
          }],
        });
        wb.setParams({ view: 'tasks', task: 'tk-1', thread: '' });
        await settle(3);
        await sendViaOmnibox('sv-task-cmd');
        unregisterTasks();
        await settle(2);
        await sendViaOmnibox('sv-task-fallback');
        await settle(6);

        // 4. Deferred-attachment send: submit on flywheel while upload is in flight, switch to settings, then resolve.
        wb.setParams({ view: 'flywheel', task: '', thread: '' });
        await settle(3);
        const wrap = document.querySelector('.imp-wb-omnibox');
        const dt = new DataTransfer();
        dt.items.add(new File([new Uint8Array([1, 2, 3])], 'note.txt', { type: 'text/plain' }));
        wrap.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
        await settle(3);
        await sendViaOmnibox('sv-deferred-fw');
        const sentBeforeUpload = Boolean(findByBody('sv-deferred-fw'));
        wb.setParams({ view: 'settings', task: '', thread: '' });
        await settle(3);
        const pendingUp = window.__pendingUploads.shift();
        if (pendingUp) pendingUp.resolve({ blobId: 'b'.repeat(64), name: 'note.txt', mime: 'text/plain', size: 3 });
        await settle(8);

        // 5. Offline outbox replay: send on v_ops-1 while offline, switch to chat, reconnect & drain.
        wb.setParams({ view: 'v_ops-1', task: '', thread: '' });
        await settle(3);
        baseTransport.setFaults({ offline: true });
        await settle(2);
        await sendViaOmnibox('sv-offline-vops');
        const queuedOffline = memState.outbox.peek().some((e) => e.status === 'queued' || e.status === 'inflight');
        wb.setParams({ view: 'chat', task: '', thread: '' });
        await settle(3);
        baseTransport.clearFaults();
        await settle(10);
        const outboxAfterDrain = memState.outbox.peek().filter((e) => e.status !== 'acked').length;

        // 6. Invalid / reserved sourceView rejected fail-closed on swarm.message.send (global + feed-scoped).
        const feedPane = document.querySelector('#pane-chat [data-widget="swarm.feed"]') ?? document.querySelector('#pane-chat');
        const badResults = [];
        for (const bad of ['', ' ', 'Chat', 'class:foo', 'view:class:foo', 'chat/x', 'chat?token=1', 'ops-']) {
          const r = await wb.dispatcher.dispatch('swarm.message.send', { text: 'sv-bad', sourceView: bad }, {
            target: feedPane,
            manifest: swarm.SWARM_FEED_MANIFEST.capabilities,
          });
          badResults.push({ bad, ok: r.ok });
        }

        // 7. Clean default density (data-source-view stamped, zero #view:chat pill text) + #view:<slug> filter.
        wb.setParams({ view: 'chat', q: '' });
        await settle(5);
        const chatNode = findByBody('sv-from-chat');
        const chatEl = chatNode ? document.querySelector('#pane-chat article.swarm-entry[data-message-id="' + chatNode.id + '"]') : null;
        const chatAttr = chatEl?.dataset?.sourceView ?? null;
        const chatHasPillText = (chatEl?.textContent ?? '').includes('view:chat');
        const agentEl = document.querySelector('#pane-chat article.swarm-entry[data-message-id="msg-zero"]');
        const agentAttr = agentEl?.dataset?.sourceView ?? null;

        wb.setParams({ view: 'chat', q: '#view:v_ops-1' });
        await settle(5);
        const filteredVops = [...document.querySelectorAll('#pane-chat article.swarm-entry')]
          .map((el) => el.dataset.messageId)
          .map((id) => memState.node(id).peek()?.body?.body ?? memState.node(id).peek()?.body?.text);

        wb.setParams({ view: 'chat', q: '#view:settings' });
        await settle(5);
        const filteredSettings = [...document.querySelectorAll('#pane-chat article.swarm-entry')]
          .map((el) => el.dataset.messageId)
          .map((id) => memState.node(id).peek()?.body?.body ?? memState.node(id).peek()?.body?.text);

        const tagsOf = (t) => findByBody(t)?.tags ?? null;
        const fallbackCommit = commits.find((c) => c.body === 'sv-task-fallback') ?? null;
        const fallbackOutbox = wb.state?.outbox?.peek?.().find((e) => e.action?.payload?.body === 'sv-task-fallback')?.action?.payload ?? null;
        return {
          tags: {
            chat: tagsOf('sv-from-chat'),
            tasks: tagsOf('sv-from-tasks'),
            flywheel: tagsOf('sv-from-flywheel'),
            settings: tagsOf('sv-from-settings'),
            vops: tagsOf('sv-from-vops'),
            threadChat: tagsOf('sv-thread-chat'),
            threadFlywheel: tagsOf('sv-thread-flywheel'),
            deferred: tagsOf('sv-deferred-fw'),
            offline: tagsOf('sv-offline-vops'),
          },
          taskCmdSourceView: taskReplies[0]?.sourceView ?? null,
          fallbackSourceView: fallbackCommit?.sourceView ?? fallbackOutbox?.sourceView ?? null,
          hadPendingUpload: Boolean(pendingUp),
          sentBeforeUpload,
          queuedOffline,
          outboxAfterDrain,
          badResults,
          badPersisted: Boolean(findByBody('sv-bad')),
          chatAttr,
          chatHasPillText,
          agentAttr,
          filteredVops,
          filteredSettings,
          widgetErrors,
        };
      })()`);

      assert.deepEqual(res['tags'], {
        chat: ['message', 'view:chat'],
        tasks: ['message', 'view:tasks'],
        flywheel: ['message', 'view:flywheel'],
        settings: ['message', 'view:settings'],
        vops: ['message', 'view:v_ops-1'],
        threadChat: ['message', 'view:chat'],
        threadFlywheel: ['message', 'view:flywheel'],
        deferred: ['message', 'view:flywheel'],
        offline: ['message', 'view:v_ops-1'],
      }, `tags mismatch: ${JSON.stringify(res)}`);
      assert.equal(res['taskCmdSourceView'], 'tasks', `res=${JSON.stringify(res)}`);
      assert.equal(res['fallbackSourceView'], 'tasks', `res=${JSON.stringify(res)}`);
      assert.equal(res['hadPendingUpload'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['sentBeforeUpload'], false, `res=${JSON.stringify(res)}`);
      assert.equal(res['queuedOffline'], true, `res=${JSON.stringify(res)}`);
      assert.equal(res['outboxAfterDrain'], 0, `res=${JSON.stringify(res)}`);
      assert.equal((res['badResults'] as Array<{ ok: boolean }>).every((r) => !r.ok), true, `res=${JSON.stringify(res)}`);
      assert.equal(res['badPersisted'], false, `res=${JSON.stringify(res)}`);
      assert.equal(res['chatAttr'], 'chat', `res=${JSON.stringify(res)}`);
      assert.equal(res['chatHasPillText'], false, `res=${JSON.stringify(res)}`);
      assert.equal(res['agentAttr'], null, `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['filteredVops'], ['sv-from-vops', 'sv-offline-vops'], `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['filteredSettings'], ['sv-from-settings'], `res=${JSON.stringify(res)}`);
      assert.deepEqual(res['widgetErrors'], [], `res=${JSON.stringify(res)}`);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('[task-399] defaults non-Chat omnibox to main, preserves drafts, supports explicit channel overrides/chip/attachments/offline/drafts resume, and fits 1440/443/375', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}; errors=${JSON.stringify(errors)}`);
      };
      const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
        await waitFrames(cdp!, 2);
      };
      const typeChars = async (text: string): Promise<void> => {
        for (const ch of text) {
          await cdp!.send('Input.insertText', { text: ch });
        }
        await waitFrames(cdp!, 3);
      };
      const setInput = async (val: string): Promise<void> => {
        await cdp!.eval(`(() => {
          const om = window.__t6342.wb.omnibox.element;
          const inp = om.inputElement;
          inp.focus();
          inp.value = ${JSON.stringify(val)};
          inp.setSelectionRange(inp.value.length, inp.value.length);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await waitFrames(cdp!, 3);
      };
      const clearInput = async (): Promise<void> => {
        await cdp!.eval(`(() => {
          const clr = document.querySelector('#workbench-omnibox [data-part="target"]:not([hidden]) [data-part="target-clear"]');
          if (clr) clr.click();
          const om = window.__t6342.wb.omnibox.element;
          const inp = om.inputElement;
          inp.focus();
          inp.value = '';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await waitFrames(cdp!, 2);
      };
      const readOmni = () => cdp!.eval<{
        view: string;
        channel: string;
        thread: string;
        kind: string;
        targetChannel: string;
        channelOverride: string;
        chipHidden: boolean;
        chipText: string;
        value: string;
        popupOpen: boolean;
        hint: string;
        placeholder: string;
      }>(`(() => {
        const wb = window.__t6342.wb;
        const p = wb.params.peek();
        const wrap = document.querySelector('[data-widget="workbench.omnibox"]');
        const om = wb.omnibox.element;
        const chip = om.querySelector('[data-part="target"]');
        const lbl = om.querySelector('[data-part="target-label"]');
        const hint = wrap?.querySelector('[data-part="command-hint"]');
        const chipHidden = !chip || chip.hidden || getComputedStyle(chip).display === 'none';
        return {
          view: p.view,
          channel: p.channel ?? '',
          thread: p.thread ?? '',
          kind: wrap?.dataset.targetKind ?? '',
          targetChannel: wrap?.dataset.targetChannel ?? '',
          channelOverride: wrap?.dataset.channelOverride ?? '',
          chipHidden,
          chipText: chipHidden ? '' : (lbl?.textContent ?? '').trim(),
          value: om.inputElement?.value ?? '',
          popupOpen: Boolean(om.popupOpen),
          hint: hint && !hint.hidden ? (hint.textContent ?? '').trim() : '',
          placeholder: om.inputElement?.placeholder ?? '',
        };
      })()`);
      const findMsg = (body: string) => cdp!.eval<{
        id: string;
        tags: string[];
        channel: string | null;
        replyTo: string | null;
        attachments: number;
        hasReplyEdge: boolean;
      } | null>(`(() => {
        const { memState, pageAc, committedEdges } = window.__t6342;
        const items = memState.query({ kind: 'nodes', tags: ['message'] }, { signal: pageAc.signal }).peek().items;
        const n = items.find((x) => (x.body?.body ?? x.body?.text) === ${JSON.stringify(body)});
        if (!n) return null;
        return {
          id: n.id,
          tags: [...n.tags].sort(),
          channel: n.body?.channel ?? null,
          replyTo: n.body?.reply_to ?? null,
          attachments: Array.isArray(n.body?.attachments) ? n.body.attachments.length : 0,
          hasReplyEdge: committedEdges.some((e) => e.src === n.id && e.kind === 'replies_to'),
        };
      })()`);
      const dropFile = async (name: string): Promise<void> => {
        await cdp!.eval(`(() => {
          const wrap = document.querySelector('.imp-wb-omnibox');
          const dt = new DataTransfer();
          dt.items.add(new File([new Uint8Array([4, 5, 6])], ${JSON.stringify(name)}, { type: 'text/plain' }));
          wrap.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
        })()`);
        await waitFrames(cdp!, 3);
      };

      await setViewport(cdp!, 1440, 900, false);
      await cdp!.send('Page.navigate', { url: `${origin}/?strictEdges=1&targeting=1` });
      await waitUntil(
        `Boolean(window.__t6342
          && document.querySelector('#pane-chat article.swarm-entry[data-message-id="msg-zero"]')
          && document.querySelector('.swarm-channel-row[data-channel="ops"]')
          && document.querySelector('.swarm-channel-row[data-channel="imp::flywheel"]')
          && window.__t6342.wb.omnibox.element.providers.some((p) => p.id === 'swarm.omnibox.go'))`,
        'targeting workbench + channels + go provider ready',
      );
      // Trigger lazy omnibox upgrade cleanly.
      await cdp!.eval('window.__t6342.wb.omnibox.focus(false)');
      await waitUntil(`Boolean(document.querySelector('.imp-wb-omnibox-meta'))`, 'omnibox upgraded');

      // 1. Hidden Chat thread & secondary channel isolation + draft preservation across every non-Chat view.
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'ops', thread: '' })`);
      await waitFrames(cdp!, 4);
      await setInput('ops-saved-draft');
      await cdp!.eval(`window.__t6342.wb.openThread('msg-zero')`);
      await waitFrames(cdp!, 4);
      await setInput('thread-saved-draft');

      const nonChatViews = ['flywheel', 'views', 'agents', 'quota', 'settings', 'diff', 'drafts', 'tasks', 'v_ops-1'] as const;
      for (const v of nonChatViews) {
        await cdp!.eval(`window.__t6342.wb.navigateView(${JSON.stringify(v)})`);
        await waitFrames(cdp!, 4);
        const snap = await readOmni();
        assert.equal(snap.kind, 'omni', `${v}: expected omni target`);
        assert.equal(snap.targetChannel, 'main', `${v}: expected targetChannel=main`);
        assert.equal(snap.chipHidden, true, `${v}: expected no target chip`);
        assert.equal(snap.value, '', `${v}: hidden thread/channel draft must not leak`);
        const body = `t399-main-${v}`;
        await setInput(body);
        await pressKey('Enter', 'Enter', 13);
        await waitUntil(`window.__t6342.sentArgs.some((a) => a.body === ${JSON.stringify(body)})`, `sent ${body}`);
        await waitFrames(cdp!, 4);
        const arg = await cdp!.eval<Record<string, unknown>>(
          `window.__t6342.sentArgs.find((a) => a.body === ${JSON.stringify(body)})`,
        );
        assert.equal(arg['channel'], 'main', `${v}: must pass explicit channel='main'`);
        assert.equal('replyTo' in arg, false, `${v}: must omit replyTo`);
        assert.equal(arg['sourceView'], v, `${v}: must preserve sourceView`);
        const msg = await findMsg(body);
        assert.ok(msg, `${v}: message stored`);
        assert.deepEqual(msg.tags, ['message', `view:${v}`]);
        assert.equal(msg.channel, null);
        assert.equal(msg.hasReplyEdge, false);
        assert.equal((await readOmni()).view, v, `${v}: must stay on current view`);
      }

      // Also isolate hidden imp::flywheel secondary channel and preserve its draft.
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'imp::flywheel', thread: '' })`);
      await waitFrames(cdp!, 4);
      await setInput('fw-saved-draft');
      await cdp!.eval(`window.__t6342.wb.navigateView('settings')`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).value, '');
      await setInput('t399-after-fw');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('t399-after-fw'))?.tags, ['message', 'view:settings']);

      // Return to Chat: local channel & thread drafts preserved and local sends keep Chat context (hidden thread chip).
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'imp::flywheel', thread: '' })`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).value, 'fw-saved-draft');
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'ops', thread: '' })`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).value, 'ops-saved-draft');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('ops-saved-draft'))?.tags, ['channel:ops', 'message', 'view:chat']);

      await cdp!.eval(`window.__t6342.wb.openThread('msg-zero')`);
      await waitFrames(cdp!, 4);
      const inThread = await readOmni();
      assert.equal(inThread.kind, 'thread');
      assert.equal(inThread.chipHidden, true, 'Chat open thread keeps redundant inline chip hidden');
      assert.equal(inThread.value, 'thread-saved-draft');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      const threadMsg = await findMsg('thread-saved-draft');
      assert.equal(threadMsg?.hasReplyEdge, true);
      assert.deepEqual(threadMsg?.tags, ['message', 'view:chat']);

      // Explicit >main override from inside open thread & secondary Chat channel stays put and drops replyTo.
      await typeChars('>main t399-main-from-thread');
      assert.equal((await readOmni()).chipText, '> main');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      const fromTh = await findMsg('t399-main-from-thread');
      assert.deepEqual(fromTh?.tags, ['message', 'view:chat']);
      assert.equal(fromTh?.hasReplyEdge, false);
      const afterFromTh = await readOmni();
      assert.equal(afterFromTh.view, 'chat');
      assert.equal(afterFromTh.thread, 'msg-zero');
      assert.equal(afterFromTh.kind, 'thread');
      assert.equal(afterFromTh.chipHidden, true);

      // Dismissed thread chip (via clear-target) on chat?channel=ops&thread=msg-zero drops to active channel ops.
      await cdp!.eval(`window.__t6342.wb.omnibox.element.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, cancelable: true, detail: { id: 'clear-target' } }))`);
      await waitFrames(cdp!, 3);
      assert.equal((await readOmni()).kind, 'omni');
      await setInput('t399-dismissed-thread-ops');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      const disTh = await findMsg('t399-dismissed-thread-ops');
      assert.deepEqual(disTh?.tags, ['channel:ops', 'message', 'view:chat']);
      assert.equal(disTh?.hasReplyEdge, false);

      // 2. Task detail: open task replies to task; override sends to channel; dismissed task chip sends to main.
      await cdp!.eval(`(() => {
        window.__t399TaskReplies = [];
        window.__t6342.wb.registerPlugin({
          plugin: 'tasks',
          pageHooks: [{ id: 'tasks', detailReplyCommandId: 'tasks.reply' }],
          commands: [{
            id: 'tasks.reply', title: 'Reply to task', description: 'Reply', category: 'Tasks', door: 'two-way', capabilities: [],
            run: (args) => { window.__t399TaskReplies.push(args); return { ok: true }; },
          }],
        });
        window.__t6342.wb.setParams({ view: 'tasks', task: 'tk-9' });
      })()`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).kind, 'task');
      await setInput('t399-task-reply');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 4);
      assert.deepEqual(
        await cdp!.eval<string[]>('window.__t399TaskReplies.map((r) => r.body)'),
        ['t399-task-reply'],
      );
      await setInput('channel:ops t399-task-override');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.equal(await cdp!.eval<number>('window.__t399TaskReplies.length'), 1);
      assert.deepEqual((await findMsg('t399-task-override'))?.tags, ['channel:ops', 'message', 'view:tasks']);
      assert.equal((await readOmni()).view, 'tasks');
      await cdp!.eval(`window.__t6342.wb.omnibox.element.dispatchEvent(new CustomEvent('imp-action', { bubbles: true, cancelable: true, detail: { id: 'clear-target' } }))`);
      await waitFrames(cdp!, 3);
      assert.equal((await readOmni()).kind, 'omni');
      await setInput('t399-task-dismissed');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('t399-task-dismissed'))?.tags, ['message', 'view:tasks']);

      // 3. Agent detail @agent prefill targets main and combines with explicit channel override.
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'agents', agent: 'alpha' })`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).value, '@alpha ');
      await cdp!.eval(`window.__t6342.wb.omnibox.focus(false)`);
      await typeChars('t399-agent-main');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('@alpha t399-agent-main'))?.tags, ['message', 'view:agents']);
      assert.equal((await readOmni()).value, '@alpha ');
      await typeChars('>ops t399-agent-ops');
      const agOv = await readOmni();
      assert.equal(agOv.chipText, '> ops');
      assert.equal(agOv.value, '@alpha t399-agent-ops');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('@alpha t399-agent-ops'))?.tags, ['channel:ops', 'message', 'view:agents']);
      assert.equal((await readOmni()).view, 'agents');

      // 4. ><channel> vs > commands, bare ><channel> nav, case-insensitive overrides, unknown-channel rejection & blockquote.
      await cdp!.eval(`window.__t6342.wb.navigateView('v_ops-1')`);
      await waitFrames(cdp!, 4);
      const countBeforeNav = await cdp!.eval<number>('window.__t6342.sentArgs.length');
      await clearInput();
      await typeChars('> Theme');
      await pressKey('Enter', 'Enter', 13);
      await clearInput();
      await typeChars('>Atlas Workstream');
      await pressKey('Enter', 'Enter', 13);
      assert.deepEqual(await cdp!.eval<string[]>('window.__goCmdHits'), ['theme', 'atlas']);
      await clearInput();
      await typeChars('> Settings');
      await waitUntil(`document.querySelector('#workbench-omnibox [data-part="option"][data-item-id="go:view:settings"]')`, '> Settings option');
      await pressKey('Enter', 'Enter', 13);
      await waitUntil(`window.__t6342.wb.params.peek().view === 'settings'`, 'navigated to settings');
      await clearInput();
      await typeChars('>ops');
      await pressKey('Enter', 'Enter', 13);
      await waitUntil(`window.__t6342.wb.params.peek().view === 'chat' && window.__t6342.wb.params.peek().channel === 'ops'`, 'bare >ops navigates');
      assert.equal(await cdp!.eval<number>('window.__t6342.sentArgs.length'), countBeforeNav, 'Go commands/nav must not post');

      await cdp!.eval(`window.__t6342.wb.navigateView('v_ops-1')`);
      await waitFrames(cdp!, 4);
      await clearInput();
      await typeChars('>OPS t399-case-ops');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('t399-case-ops'))?.tags, ['channel:ops', 'message', 'view:v_ops-1']);
      await setInput('CHANNEL:IMP::Flywheel t399-case-fw');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('t399-case-fw'))?.tags, ['channel:imp::flywheel', 'message', 'view:v_ops-1']);
      assert.equal((await readOmni()).view, 'v_ops-1');

      // Unknown channels fail closed with inline feedback and keep draft intact.
      const countBeforeBad = await cdp!.eval<number>('window.__t6342.sentArgs.length');
      for (const bad of ['channel:typo keep-one', '>typo keep-two', '>imp::hidden keep-three']) {
        await setInput(bad);
        await pressKey('Enter', 'Enter', 13);
        const snap = await readOmni();
        assert.match(snap.hint, /Unknown channel/, `${bad}: expected Unknown channel hint`);
        assert.equal(snap.value, bad, `${bad}: draft must stay intact`);
        assert.equal(await cdp!.eval<number>('window.__t6342.sentArgs.length'), countBeforeBad, `${bad}: must not send`);
      }
      // Markdown blockquote ('> ' + Escape) still sends literally to main.
      await clearInput();
      await typeChars('> zzzz-quoted');
      await pressKey('Escape', 'Escape', 27);
      await typeChars(' text');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('> zzzz-quoted text'))?.tags, ['message', 'view:v_ops-1']);

      // 5. Removable chip: Tab (prefix & exact), click Post-to option, clear via x & Backspace-at-0 preserving text.
      await cdp!.eval(`window.__t6342.wb.navigateView('flywheel')`);
      await waitFrames(cdp!, 4);
      await clearInput();
      await typeChars('>op');
      await pressKey('Tab', 'Tab', 9);
      let chipSnap = await readOmni();
      assert.equal(chipSnap.view, 'flywheel');
      assert.equal(chipSnap.chipText, '> ops');
      assert.equal(chipSnap.channelOverride, 'ops');
      assert.equal(chipSnap.popupOpen, false);
      await typeChars('keep-after-x');
      await cdp!.eval(`document.querySelector('#workbench-omnibox [data-part="target-clear"]').click()`);
      await waitFrames(cdp!, 3);
      chipSnap = await readOmni();
      assert.equal(chipSnap.chipHidden, true);
      assert.equal(chipSnap.targetChannel, 'main');
      assert.equal(chipSnap.value, 'keep-after-x');

      await clearInput();
      await typeChars('>ops');
      await pressKey('Tab', 'Tab', 9);
      assert.equal((await readOmni()).view, 'flywheel', 'exact >ops + Tab targets chip instead of navigating');
      assert.equal((await readOmni()).channelOverride, 'ops');

      await clearInput();
      await typeChars('>imp::flywheel');
      await waitUntil(
        `document.querySelector('#workbench-omnibox [data-item-id="workbench.target:channel:imp::flywheel"]')`,
        'Post to > imp::flywheel option',
      );
      await cdp!.eval(`document.querySelector('#workbench-omnibox [data-item-id="workbench.target:channel:imp::flywheel"]').click()`);
      await waitFrames(cdp!, 3);
      assert.equal((await readOmni()).chipText, '> imp::flywheel');
      assert.equal((await readOmni()).view, 'flywheel');
      await typeChars('keep-after-bs');
      await cdp!.eval(`window.__t6342.wb.omnibox.element.inputElement.setSelectionRange(0, 0)`);
      await pressKey('Backspace', 'Backspace', 8);
      chipSnap = await readOmni();
      assert.equal(chipSnap.chipHidden, true);
      assert.equal(chipSnap.targetChannel, 'main');
      assert.equal(chipSnap.value, 'keep-after-bs');

      // 6. Attachment-only send with chip + deferred-attachment upload across view/draft-key switch.
      await clearInput();
      await typeChars('>ops ');
      await dropFile('only.txt');
      await cdp!.eval(`window.__pendingUploads.shift()?.resolve({ blobId: 'c'.repeat(64), name: 'only.txt', mime: 'text/plain', size: 3 })`);
      await waitFrames(cdp!, 5);
      await cdp!.eval(`document.querySelector('#workbench-omnibox [data-part="send"]').click()`);
      await waitFrames(cdp!, 6);
      const attOnly = await findMsg('');
      assert.ok(attOnly, 'attachment-only message stored');
      assert.equal(attOnly.attachments, 1);
      assert.deepEqual(attOnly.tags, ['channel:ops', 'message', 'view:flywheel']);
      assert.equal((await readOmni()).chipHidden, true);

      await typeChars('>imp::flywheel ');
      await dropFile('defer.txt');
      await typeChars('t399-deferred-ov');
      await pressKey('Enter', 'Enter', 13);
      assert.equal(await findMsg('t399-deferred-ov'), null, 'must wait for in-flight upload');
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'ops', thread: '' })`);
      await waitFrames(cdp!, 4);
      await cdp!.eval(`window.__pendingUploads.shift()?.resolve({ blobId: 'd'.repeat(64), name: 'defer.txt', mime: 'text/plain', size: 3 })`);
      await waitUntil(`window.__t6342.sentArgs.some((a) => a.body === 't399-deferred-ov')`, 'deferred override sent');
      await waitFrames(cdp!, 5);
      const defMsg = await findMsg('t399-deferred-ov');
      assert.deepEqual(defMsg?.tags, ['channel:imp::flywheel', 'message', 'view:flywheel']);
      assert.equal(defMsg?.attachments, 1);
      assert.equal((await readOmni()).view, 'chat');

      // 7. Offline outbox enqueue/replay for both swarm.message.send and fallback reply.send.
      await cdp!.eval(`window.__t6342.wb.navigateView('v_ops-1')`);
      await waitFrames(cdp!, 4);
      await cdp!.eval(`window.__t6342.baseTransport.setFaults({ offline: true })`);
      await setInput('>ops t399-offline-swarm');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 4);
      assert.equal(
        await cdp!.eval<boolean>(`window.__t6342.memState.outbox.peek().some((e) => e.status === 'queued' || e.status === 'inflight')`),
        true,
      );
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: '', thread: '' })`);
      await waitFrames(cdp!, 3);
      await cdp!.eval(`window.__t6342.baseTransport.clearFaults()`);
      await waitUntil(`window.__t6342.memState.outbox.peek().every((e) => e.status === 'acked')`, 'swarm outbox drained');
      assert.deepEqual((await findMsg('t399-offline-swarm'))?.tags, ['channel:ops', 'message', 'view:v_ops-1']);

      await cdp!.eval(`(async () => {
        const { wb } = window.__t6342;
        const omniMod = await import('@plugin/workbench/omnibox.js');
        window.__offlineReply = true;
        wb.setOnline(false);
        await omniMod.enqueueReplySend(wb.state, {
          target: { kind: 'omni' },
          body: 't399-offline-reply',
          mentions: [],
          attachments: [],
          channel: 'imp::flywheel',
          sourceView: 'quota',
        });
      })()`);
      assert.equal(
        await cdp!.eval<boolean>(`window.__t6342.commits.some((c) => c.body === 't399-offline-reply')`),
        false,
      );
      await cdp!.eval(`window.__offlineReply = false; window.__t6342.wb.setOnline(true);`);
      await waitUntil(`window.__t6342.commits.some((c) => c.body === 't399-offline-reply')`, 'reply.send drained');
      const replyCommit = await cdp!.eval<Record<string, unknown>>(
        `window.__t6342.commits.find((c) => c.body === 't399-offline-reply')`,
      );
      assert.equal(replyCommit['channel'], 'imp::flywheel');
      assert.equal(replyCommit['sourceView'], 'quota');

      // 8. DraftStore & /?view=drafts resume preserves channelOverride chip and originating view.
      await cdp!.eval(`window.__t6342.wb.navigateView('quota')`);
      await waitFrames(cdp!, 4);
      await clearInput();
      await typeChars('>ops t399-resume-ov');
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'imp::flywheel', thread: '' }); window.__t6342.wb.drafts.flush();`);
      await waitFrames(cdp!, 4);
      assert.equal((await readOmni()).chipHidden, true);
      assert.equal(await cdp!.eval<string | undefined>(`window.__t6342.savedDrafts.omni?.channelOverride`), 'ops');
      await cdp!.eval(`window.__t6342.wb.navigateView('drafts')`);
      await waitUntil(`document.querySelector('[data-draft-key="omni"] [data-action="resume-draft"]')`, 'drafts omni row');
      const rowText = await cdp!.eval<string>(`document.querySelector('[data-draft-key="omni"]')?.textContent ?? ''`);
      assert.match(rowText, /> ops/);
      await cdp!.eval(`document.querySelector('[data-draft-key="omni"] [data-action="resume-draft"]').click()`);
      await waitFrames(cdp!, 4);
      const resumed = await readOmni();
      assert.equal(resumed.view, 'quota');
      assert.equal(resumed.value, 't399-resume-ov');
      assert.equal(resumed.chipText, '> ops');
      assert.equal(resumed.channelOverride, 'ops');
      await pressKey('Enter', 'Enter', 13);
      await waitFrames(cdp!, 5);
      assert.deepEqual((await findMsg('t399-resume-ov'))?.tags, ['channel:ops', 'message', 'view:quota']);
      assert.equal((await readOmni()).view, 'quota');
      assert.equal((await readOmni()).chipHidden, true);

      // 9. Viewport geometry at 1440x900, 443x862, and 375x812 (0px overflow, <=52.5px bare bar, >=44px coarse clear).
      for (const [w, h, coarse] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
        await setViewport(cdp!, w, h, coarse);
        await clearInput();
        const bare = await cdp!.eval<{ overflow: number; barH: number }>(`(() => ({
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          barH: document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect().height,
        }))()`);
        assert.ok(bare.overflow <= 0, `${w}x${h} bare overflow=${bare.overflow}`);
        assert.ok(bare.barH <= 52.5, `${w}x${h} bare barH=${bare.barH}`);
        await typeChars('>imp::flywheel ');
        const withChip = await cdp!.eval<{ overflow: number; fits: boolean; clrW: number; clrH: number }>(`(() => {
          const bar = document.querySelector('#workbench-omnibox [data-part="bar"]').getBoundingClientRect();
          const chip = document.querySelector('#workbench-omnibox [data-part="target"]').getBoundingClientRect();
          const clr = document.querySelector('#workbench-omnibox [data-part="target-clear"]').getBoundingClientRect();
          return {
            overflow: document.documentElement.scrollWidth - window.innerWidth,
            fits: chip.width > 0 && chip.left >= bar.left - 0.5 && chip.right <= bar.right + 0.5,
            clrW: clr.width,
            clrH: clr.height,
          };
        })()`);
        assert.ok(withChip.overflow <= 0, `${w}x${h} chip overflow=${withChip.overflow}`);
        assert.equal(withChip.fits, true, `${w}x${h} chip must fit inside omnibox bar`);
        if (coarse) {
          assert.ok(withChip.clrW >= 44 && withChip.clrH >= 44, `${w}x${h} clear target ${withChip.clrW}x${withChip.clrH} < 44`);
        }
      }

      assert.deepEqual(await cdp!.eval<string[]>('window.__t6342.widgetErrors'), []);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('task-412: tightens Chat feed, thread, drawer & prose spacing with aligned body columns, single-layer hover, compact pills & >=44px non-overlapping coarse hit boxes', async (t) => {
      const waitMounted = async () => {
        const deadline = Date.now() + 15_000;
        while (Date.now() < deadline) {
          const ok = await cdp!
            .eval<boolean>('Boolean(window.__t6342 && document.querySelector(\'#pane-chat [data-message-id="msg-many"] .swarm-reply-bar\'))')
            .catch(() => false);
          if (ok) return;
          await new Promise((r) => setTimeout(r, 50));
        }
        throw new Error('timed out waiting for task-412 workbench feed mount');
      };

      const errBefore = errors.length;
      await cdp!.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });

      // 1. Live workbench feed + open thread + channel drawer + density audit across 4 viewports, dark/light & CLS.
      const liveMetrics: Record<string, unknown> = {};
      const liveFailures: string[] = [];
      for (const [w, h, coarse] of [
        [375, 812, true],
        [443, 862, true],
        [1024, 768, false],
        [1440, 900, false],
      ] as const) {
        await setViewport(cdp!, w, h, coarse);
        await cdp!.send('Page.navigate', { url: `${origin}/` });
        await waitMounted();
        await waitFrames(cdp!, 4);
        await resetDensityCls(cdp!);
        await waitFrames(cdp!, 3);

        // Add a second channel so the real channel drawer can be inspected, and a second compact 0-reply pair.
        const m = await cdp!.eval<{
          inlineStart: number;
          inlineEnd: number;
          entryPadT: number;
          entryPadB: number;
          imPadT: number;
          imPadB: number;
          avatarGap: number;
          rowGap: number;
          fullToFullGap: number;
          oneH: number;
          zeroH: number;
          compactOneH: number;
          actH: number;
          barH: number;
          btnW: number;
          btnH: number;
          logPadT: number;
          logPadB: number;
          feedBarPad: string;
          docOv: number;
          feedOv: number;
          slopHits: { top: boolean; bot: boolean; left: boolean; right: boolean; mid: boolean };
          adjOverlaps: string[];
        }>(`(async () => {
          const one = document.querySelector('#pane-chat [data-message-id="msg-one"]');
          const many = document.querySelector('#pane-chat [data-message-id="msg-many"]');
          const zero = document.querySelector('#pane-chat [data-message-id="msg-zero"]');
          const cOne = document.querySelector('#pane-chat [data-message-id="msg-compact-one"]');
          const im = one.querySelector(':scope > imp-message');
          const av = im.querySelector('.imp-message-avatar');
          const head = im.querySelector('.imp-message-header');
          const body = im.querySelector('.imp-message-body:not([hidden]), .swarm-msg-body');
          const act = one.querySelector('.swarm-entry-actions');
          const bar = act.querySelector('.swarm-reply-bar');
          const zBtn = zero.querySelector('.swarm-reply-action');
          const manyHead = many.querySelector('.imp-message-header');
          const oneR = one.getBoundingClientRect();
          const avR = av.getBoundingClientRect();
          const actR = act.getBoundingClientRect();
          const barR = bar.getBoundingClientRect();
          const zBtnR = zBtn.getBoundingClientRect();
          const ecs = getComputedStyle(one);
          const ics = getComputedStyle(im);
          const log = document.querySelector('#pane-chat .imp-feed-log');
          const lcs = getComputedStyle(log);
          const fb = document.querySelector('#pane-chat .swarm-feed-bar');
          const fbcs = getComputedStyle(fb);
          const hitOf = (el) => {
            const r = el.getBoundingClientRect();
            const cs = getComputedStyle(el);
            const ps = getComputedStyle(el, '::after');
            let l = r.left, t = r.top, ri = r.right, b = r.bottom;
            if (ps.content !== 'none' && ps.content !== 'normal' && ps.position === 'absolute' && ps.pointerEvents !== 'none') {
              const pw = parseFloat(ps.width) || 0, ph = parseFloat(ps.height) || 0;
              if (pw > 0 && ph > 0) {
                const pl = r.left + (parseFloat(cs.borderLeftWidth) || 0) + (parseFloat(ps.left) || 0);
                const pt = r.top + (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(ps.top) || 0);
                l = Math.min(l, pl); t = Math.min(t, pt); ri = Math.max(ri, pl + pw); b = Math.max(b, pt + ph);
              }
            }
            return { l, t, r: ri, b, w: ri - l, h: b - t };
          };
          const feed = document.querySelector('#pane-chat imp-feed');
          feed.scrollToItem('msg-one', { align: 'center' });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const bh = hitOf(bar);
          const mx = (bh.l + bh.r) / 2, my = (bh.t + bh.b) / 2;
          const isBar = (x, y) => Boolean(document.elementFromPoint(x, y)?.closest('.swarm-reply-bar') === bar);
          const slopHits = {
            top: isBar(mx, bh.t + 1),
            bot: isBar(mx, bh.b - 1),
            left: isBar(bh.l + 1, my),
            right: isBar(bh.r - 1, my),
            mid: isBar(mx, my),
          };
          const actionBtns = [...document.querySelectorAll('#pane-chat .swarm-entry-actions > imp-button')].map((el) => ({
            id: el.closest('article')?.dataset.messageId || '?',
            box: hitOf(el),
          }));
          const adjOverlaps = [];
          for (let i = 0; i < actionBtns.length; i++) {
            for (let j = i + 1; j < actionBtns.length; j++) {
              const a = actionBtns[i], b = actionBtns[j];
              const ow = Math.min(a.box.r, b.box.r) - Math.max(a.box.l, b.box.l);
              const oh = Math.min(a.box.b, b.box.b) - Math.max(a.box.t, b.box.t);
              if (ow > 0.5 && oh > 0.5) adjOverlaps.push(a.id + '/' + b.id + ':' + ow.toFixed(1) + 'x' + oh.toFixed(1));
            }
          }
          const sc = document.querySelector('#pane-chat imp-feed imp-scroll');
          return {
            inlineStart: Math.round((avR.left - oneR.left) * 10) / 10,
            inlineEnd: Math.round((oneR.right - actR.right) * 10) / 10,
            entryPadT: parseFloat(ecs.paddingTop),
            entryPadB: parseFloat(ecs.paddingBottom),
            imPadT: parseFloat(ics.paddingTop),
            imPadB: parseFloat(ics.paddingBottom),
            avatarGap: Math.round((head.getBoundingClientRect().left - avR.right) * 10) / 10,
            rowGap: parseFloat(ics.rowGap),
            fullToFullGap: Math.round((manyHead.getBoundingClientRect().top - body.getBoundingClientRect().bottom) * 10) / 10,
            oneH: Math.round(oneR.height * 10) / 10,
            zeroH: Math.round(zero.getBoundingClientRect().height * 10) / 10,
            compactOneH: Math.round(cOne.getBoundingClientRect().height * 10) / 10,
            actH: Math.round(actR.height * 10) / 10,
            barH: Math.round(barR.height * 10) / 10,
            btnW: Math.round(zBtnR.width * 10) / 10,
            btnH: Math.round(zBtnR.height * 10) / 10,
            logPadT: parseFloat(lcs.paddingTop),
            logPadB: parseFloat(lcs.paddingBottom),
            feedBarPad: fbcs.paddingTop + ' ' + fbcs.paddingLeft,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            feedOv: sc.scrollWidth - sc.clientWidth,
            slopHits,
            adjOverlaps,
          };
        })()`);
        liveMetrics[`${w}x${h}`] = m;

        for (const [theme, scheme] of [['warm-paper', 'light'], ['terminal-one-dark', 'dark']] as const) {
          await cdp!.eval(`(() => { const el = document.documentElement; el.dataset.theme = ${JSON.stringify(theme)}; el.dataset.scheme = ${JSON.stringify(scheme)}; el.style.colorScheme = ${JSON.stringify(scheme)}; })()`);
          await waitFrames(cdp!, 2);
          const rep = await auditLayoutDensity(cdp!, {
            name: `t412@${w}x${h}-${scheme}`,
            mobile: coarse,
            scopeSelector: '#pane-chat',
            scrollerSelector: '#pane-chat imp-feed imp-scroll',
            chromeSelectors: ['#pane-topbar', '#pane-bottombar', '#pane-omnibox', '.imp-wb-omnibox-dock'],
            rowGroups: [{
              label: 'single-line-message',
              selector: '#pane-chat article:is([data-message-id="msg-zero"], [data-message-id="msg-one"])',
              maxHeightPx: coarse ? 64 : 56,
            }],
            hitOverlapSelectors: ['#pane-chat article[data-message-id]'],
            clsMode: scheme === 'light' ? 'sinceReset' : 'none',
          });
          if (!rep.ok) liveFailures.push(`${w}x${h}/${scheme}: ${JSON.stringify(rep.violations)}`);
        }
        const fv = await auditFocusVisible(cdp!, [
          '#pane-chat [data-message-id="msg-one"] button[data-part="avatar-btn"]',
          '#pane-chat [data-message-id="msg-one"] button.imp-message-author',
          '#pane-chat [data-message-id="msg-one"] .swarm-reply-bar',
          '#pane-chat [data-message-id="msg-zero"] .swarm-reply-action',
        ]);
        for (const s of fv) if (!s.ok) liveFailures.push(`${w}x${h}/focus: ${JSON.stringify(s)}`);
        if (coarse) {
          if (!Object.values(m.slopHits).every(Boolean)) liveFailures.push(`${w}x${h}/slopHits: ${JSON.stringify(m.slopHits)}`);
          if (m.adjOverlaps.length > 0) liveFailures.push(`${w}x${h}/adjOverlaps: ${m.adjOverlaps.join(',')}`);
        }
        if (w === 443) {
          await cdp!.eval(`(() => {
            const el = document.documentElement;
            el.dataset.theme = 'terminal-one-dark'; el.dataset.scheme = 'dark'; el.style.colorScheme = 'dark';
          })()`);
          await waitFrames(cdp!, 2);
          await maybeShot(cdp!, 't412-live-443x862-dark');
        }
      }

      // 2. Single-layer hover check on 1440x900 fine pointer (outer .swarm-entry tints; inner <imp-message> stays transparent).
      await setViewport(cdp!, 1440, 900, false);
      const hoverPt = await cdp!.eval<{ x: number; y: number }>(`(() => {
        const el = document.documentElement;
        el.dataset.theme = 'warm-paper'; el.dataset.scheme = 'light'; el.style.colorScheme = 'light';
        const r = document.querySelector('#pane-chat [data-message-id="msg-one"] imp-message').getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
      })()`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: hoverPt.x, y: hoverPt.y });
      await waitFrames(cdp!, 2);
      const hoverBg = await cdp!.eval<{ entryBg: string; imBg: string; imCascadeBg: string; imHovered: boolean; entryHovered: boolean; hoverMq: boolean }>(`(() => {
        const art = document.querySelector('#pane-chat [data-message-id="msg-one"]');
        const im = art.querySelector(':scope > imp-message');
        const imBg = getComputedStyle(im).backgroundColor;
        // Also confirm @layer widgets suppresses an active @layer components :hover tint.
        const probe = document.createElement('style');
        probe.textContent = '@layer components { @scope (imp-message) { :scope:hover { background-color: var(--imp-state-hover); } } }';
        document.head.appendChild(probe);
        const imCascadeBg = getComputedStyle(im).backgroundColor;
        probe.remove();
        return {
          entryBg: getComputedStyle(art).backgroundColor,
          imBg,
          imCascadeBg,
          imHovered: im.matches(':hover'),
          entryHovered: art.matches(':hover'),
          hoverMq: matchMedia('(hover: hover) and (pointer: fine)').matches,
        };
      })()`);

      // 3. All row variants, prose rhythm, unread divider, thread (22.5rem split), activity, drawer & skeleton
      //    across 375/443/1024/1440, LTR & RTL, density 0.85/1/1.15, text-scale 1/1.25, and forced-colors.
      await cdp!.eval(`(async () => {
        const { renderStreamRow, ensureMessageComponents } = await import('@plugin/swarm/message_body.js');
        const { applyEntryProvenance } = await import('@plugin/swarm/provenance.js');
        const { applyEntryWaiting } = await import('@plugin/swarm/waiting.js');
        const { applyEntryActivity, createThreadActivityBar } = await import('@plugin/swarm/activity_preview.js');
        const { syncEntryMentionState, updateReplyBarEl } = await import('@plugin/swarm/mentions.js');
        const { createDelayedLoader } = await import('@plugin/swarm/channel_mute.js');
        const { defineSkeleton } = await import('@imp/components/skeleton.js');
        await import('@imp/components/drawer.js');
        await import('@imp/components/row.js');
        const { defineStack } = await import('@imp/components/stack.js');
        const { signal } = await import('@imp/core/reactive.js');
        ensureMessageComponents(); defineSkeleton(); defineStack();

        const ac = new AbortController();
        const now = Date.UTC(2026, 11, 20, 5, 0, 0);
        const mkMsg = (id, author, body, extra = {}) => ({
          id, seq: 1, createdAt: now, updatedAt: now, version: 1,
          author, authorKind: author === 'lead' || author === 'worker1' ? 'agent' : 'human',
          body, status: 'sent', pending: false, tainted: false,
          tags: ['message'], mentions: [], about: [], cites: [], attachments: [],
          replyCount: 0, replyAuthors: [], lastReplyAt: null, rootId: null,
          ...extra,
        });
        const hooks = {
          signal: ac.signal,
          getKnowledge: () => new Map(),
          onOpenThread: () => {},
          onOpenProfile: () => {},
          onRetry: () => {},
          onRestoreDraft: () => {},
          onZoomImage: () => {},
          onToggleAudit: () => {},
          getProfileContext: () => ({ selfId: 'jdoe' }),
        };
        const outboxHooks = {
          ...hooks,
          outboxState: {
            sync: signal({ storeId: 'default', phase: 'offline', online: false }),
            outbox: signal([]),
          },
        };

        const host = document.createElement('div');
        host.id = 't412-stage';
        host.style.cssText = 'position:fixed;inset-block-start:0;inset-inline:0;block-size:3200px;z-index:9999;display:flex;background:var(--imp-surface-2);color:var(--imp-fg);overflow:hidden;';

        const buildColumn = (inThread) => {
          const rows = [];
          const full1 = renderStreamRow(document, { kind: 'message', key: 'f1', message: mkMsg('f1', 'jdoe', 'First message line.'), compact: false }, hooks, { inThread, nowMs: now });
          full1.dataset.v = 'full';
          // Add hover toolbar matching reactions.ts placement.
          const addRowActions = (art) => {
            const target = art.querySelector(':scope > imp-message') || art;
            const tb = document.createElement('div');
            tb.className = 'swarm-row-actions';
            tb.setAttribute('role', 'toolbar');
            const b = document.createElement('button');
            b.type = 'button'; b.className = 'swarm-rx-trigger'; b.setAttribute('aria-label', 'React');
            b.textContent = '+';
            tb.appendChild(b);
            target.insertBefore(tb, target.querySelector(':scope > .swarm-entry-actions'));
          };
          addRowActions(full1);
          rows.push(full1);

          const c1 = renderStreamRow(document, { kind: 'message', key: 'c1', message: mkMsg('c1', 'jdoe', 'Compact follow-up one.'), compact: true }, hooks, { inThread, nowMs: now });
          c1.dataset.v = 'compact1';
          rows.push(c1);

          const c2 = renderStreamRow(document, { kind: 'message', key: 'c2', message: mkMsg('c2', 'jdoe', 'Compact follow-up two.'), compact: true }, hooks, { inThread, nowMs: now });
          c2.dataset.v = 'compact2';
          rows.push(c2);

          const cMent = renderStreamRow(document, { kind: 'message', key: 'cm', message: mkMsg('cm', 'lead', 'Compact ping @jdoe.', { mentions: ['jdoe'] }), compact: true }, hooks, { inThread, nowMs: now });
          cMent.dataset.v = 'compact-mention';
          syncEntryMentionState(cMent, true, true, 'lead');
          rows.push(cMent);

          const cRep = renderStreamRow(document, { kind: 'message', key: 'cr', message: mkMsg('cr', 'jdoe', 'Compact replied note.', { replyCount: 14, replyAuthors: ['lead'], lastReplyAt: now }), compact: true }, hooks, { inThread, nowMs: now });
          cRep.dataset.v = 'compact-replied';
          if (!inThread) {
            updateReplyBarEl(cRep, cRep.querySelector('.swarm-reply-bar'), { replyCount: 14, replyAuthors: ['lead'], lastReplyAt: now }, 6, now, 4);
            applyEntryActivity(cRep, { phase: 'working', agents: ['lead'], count: 1, label: '@lead working' });
          }
          rows.push(cRep);

          const fullMent = renderStreamRow(document, { kind: 'message', key: 'fm', message: mkMsg('fm', 'lead', 'Hey @jdoe, shipped.', { mentions: ['jdoe'], replyCount: 9, replyAuthors: ['lead'], lastReplyAt: now }), compact: false }, hooks, { inThread, nowMs: now });
          fullMent.dataset.v = 'full-mention';
          syncEntryMentionState(fullMent, true, true, 'lead');
          if (!inThread) updateReplyBarEl(fullMent, fullMent.querySelector('.swarm-reply-bar'), { replyCount: 9, replyAuthors: ['lead'], lastReplyAt: now }, 5, now, 4);
          addRowActions(fullMent);
          rows.push(fullMent);

          const fullRx = renderStreamRow(document, { kind: 'message', key: 'frx', message: mkMsg('frx', 'lead', 'Reacted update line.'), compact: false }, hooks, { inThread, nowMs: now });
          fullRx.dataset.v = 'full-rx';
          rows.push(fullRx);

          const fullPw = renderStreamRow(document, { kind: 'message', key: 'fpw', message: mkMsg('fpw', 'jdoe', 'Row with provenance and waiting.', { replyCount: 2, replyAuthors: ['lead'], lastReplyAt: now }), compact: false }, hooks, { inThread, nowMs: now });
          fullPw.dataset.v = 'full-pw';
          applyEntryProvenance(fullPw, [{ id: 'task-99', kind: 'task', title: 'Tighten chat spacing cleanly', status: 'done' }], () => {});
          applyEntryWaiting(fullPw, [{
            key: 'me',
            target: { kind: 'human', id: 'jdoe', wait_target: 'human:jdoe' },
            targets: [{ kind: 'human', id: 'jdoe', wait_target: 'human:jdoe' }],
            isMe: true,
            sources: [{ nodeId: 'fpw', kind: 'message', version: 1, waitTarget: 'human:jdoe' }],
          }], () => {}, undefined, { onActivate: () => {} }, 'fpw');
          rows.push(fullPw);

          const cPw = renderStreamRow(document, { kind: 'message', key: 'cpw', message: mkMsg('cpw', 'jdoe', 'Compact with provenance.'), compact: true }, hooks, { inThread, nowMs: now });
          cPw.dataset.v = 'compact-pw';
          applyEntryProvenance(cPw, [{ id: 'task-100', kind: 'task', title: 'Follow-up task', status: 'in_progress' }], () => {});
          rows.push(cPw);

          const fullAtt = renderStreamRow(document, { kind: 'message', key: 'fatt', message: mkMsg('fatt', 'worker1', 'Attached notes and embed.', {
            attachments: [
              { blobId: 'b1', name: 'spec.txt', mime: 'text/plain', size: 12 },
              { blobId: 'b2', name: 'log.txt', mime: 'text/plain', size: 24 },
            ],
          }), compact: false }, hooks, { inThread, nowMs: now });
          fullAtt.dataset.v = 'full-att';
          const emb = document.createElement('div');
          emb.className = 'swarm-embed-frame';
          fullAtt.querySelector('.swarm-msg-body').appendChild(emb);
          rows.push(fullAtt);

          const fullFail = renderStreamRow(document, { kind: 'message', key: 'ff', message: mkMsg('ff', 'jdoe', 'Failed send row.', { status: 'failed', errorMessage: 'Offline' }), compact: false }, hooks, { inThread, nowMs: now });
          fullFail.dataset.v = 'full-fail';
          rows.push(fullFail);

          const cFail = renderStreamRow(document, { kind: 'message', key: 'cf', message: mkMsg('cf', 'jdoe', 'Compact failed row.', { status: 'failed', errorMessage: 'Offline' }), compact: true }, hooks, { inThread, nowMs: now });
          cFail.dataset.v = 'compact-fail';
          rows.push(cFail);

          const fullOb = renderStreamRow(document, { kind: 'message', key: 'fob', message: mkMsg('fob', 'jdoe', 'Queued outbox row.', { pending: true, pendingStatus: 'queued', clientOpId: 'op-1' }), compact: false }, outboxHooks, { inThread, nowMs: now });
          fullOb.dataset.v = 'full-outbox';
          rows.push(fullOb);

          const audit = renderStreamRow(document, { kind: 'audit', key: 'a1', message: mkMsg('a1', 'system', 'Worker joined channel', { authorKind: 'system' }) }, hooks, { inThread, nowMs: now });
          audit.dataset.v = 'audit';
          rows.push(audit);

          const cluster = renderStreamRow(document, { kind: 'audit-cluster', key: 'ac1', messages: [mkMsg('a2', 'system', 'One', { authorKind: 'system' }), mkMsg('a3', 'system', 'Two', { authorKind: 'system' })], expanded: false }, hooks, { inThread, nowMs: now });
          cluster.dataset.v = 'audit-cluster';
          rows.push(cluster);

          const prose = [
            'Paragraph one with \`inline\` code.',
            'Paragraph two right below.',
            '### Section heading',
            'Heading body paragraph.',
            '- First item\\n- Second item',
            '\`\`\`ts\\nconst ok = true;\\n\`\`\`',
            '| Col A | Col B |\\n| --- | --- |\\n| 1 | 2 |',
          ].join('\\n\\n');
          const fullProse = renderStreamRow(document, { kind: 'message', key: 'fp', message: mkMsg('fp', 'lead', prose), compact: false }, hooks, { inThread, nowMs: now });
          fullProse.dataset.v = 'full-prose';
          rows.push(fullProse);

          const cProse = renderStreamRow(document, { kind: 'message', key: 'cp', message: mkMsg('cp', 'lead', 'Compact para one.\\n\\nCompact para two.'), compact: true }, hooks, { inThread, nowMs: now });
          cProse.dataset.v = 'compact-prose';
          rows.push(cProse);

          return rows;
        };

        const feedSec = document.createElement('section');
        feedSec.className = 'swarm-feed';
        feedSec.id = 't412-feed';
        feedSec.style.cssText = 'flex:1 1 0;min-inline-size:0;block-size:100%;';
        const strip = document.createElement('div');
        strip.className = 'swarm-feed-strip';
        strip.appendChild(Object.assign(document.createElement('span'), { textContent: 'Waiting' }));
        const feedEl = document.createElement('imp-feed');
        feedEl.className = 'swarm-feed-stream';
        const feedRows = buildColumn(false);
        const feedMap = new Map(feedRows.map((el) => [el.dataset.v, el]));
        feedEl.itemKey = (k) => k;
        feedEl.renderItem = (k) => feedMap.get(k);
        feedEl.overscan = 40;
        feedSec.append(strip, feedEl);

        const threadAside = document.createElement('aside');
        threadAside.className = 'swarm-thread';
        threadAside.id = 't412-thread';
        threadAside.dataset.layout = 'split';
        threadAside.dataset.open = 'true';
        threadAside.style.flex = '0 0 auto';
        const thHdr = document.createElement('header');
        thHdr.className = 'swarm-thread-header';
        thHdr.append(
          Object.assign(document.createElement('h2'), { className: 'swarm-thread-title', textContent: 'Thread' }),
          Object.assign(document.createElement('span'), { className: 'swarm-thread-count', textContent: '3 replies' }),
        );
        const thProv = document.createElement('div');
        thProv.className = 'swarm-thread-provenance';
        thProv.appendChild(Object.assign(document.createElement('span'), { className: 'imp-control swarm-prov-pill', textContent: 'Done' }));
        const thFeed = document.createElement('imp-feed');
        thFeed.className = 'swarm-thread-stream';
        const divRow = renderStreamRow(document, { kind: 'replies-divider', key: 'div', count: 3 }, hooks, { inThread: true, nowMs: now });
        divRow.dataset.v = 'divider';
        const thRows = buildColumn(true);
        thRows.splice(1, 0, divRow);
        const thMap = new Map(thRows.map((el) => [el.dataset.v, el]));
        thFeed.itemKey = (k) => k;
        thFeed.renderItem = (k) => thMap.get(k);
        thFeed.overscan = 40;
        const actBar = createThreadActivityBar(document, { signal: ac.signal, now: () => now });
        actBar.el.hidden = false;
        const actDet = actBar.el.querySelector('.swarm-activity-details');
        if (actDet) actDet.hidden = false;
        threadAside.append(thHdr, thProv, thFeed, actBar.el);

        // Standalone <imp-markdown> outside feed/message must stay untouched.
        const soloMd = document.createElement('imp-markdown');
        soloMd.id = 't412-solo-md';
        soloMd.style.cssText = 'position:fixed;inset-block-start:-9999px;inline-size:400px;';
        soloMd.src = 'Solo one.\\n\\nSolo two.\\n\\n### Solo heading';

        // Channel drawer & delayed skeleton probes.
        const drw = document.createElement('imp-drawer');
        drw.className = 'swarm-channel-drawer swarm-channel-ui';
        drw.id = 't412-drawer';
        drw.style.cssText = 'position:fixed;inset-block-start:-9999px;visibility:hidden;';
        const chList = document.createElement('nav');
        chList.className = 'swarm-channel-list';
        const chLbl = Object.assign(document.createElement('div'), { className: 'swarm-channel-group-label', textContent: 'Plugins' });
        const chRow = document.createElement('imp-row');
        chRow.title = 'main';
        chList.append(chLbl, chRow);
        drw.appendChild(chList);

        const loader = createDelayedLoader(document, 2, true, ac.signal, undefined, 0);
        loader.el.id = 't412-loader';
        loader.el.style.cssText = 'position:fixed;inset-block-start:-9999px;inline-size:400px;block-size:200px;';

        host.append(feedSec, threadAside);
        document.body.append(host, soloMd, drw, loader.el);
        loader.sync(true, feedEl);
        feedEl.items = [...feedMap.keys()];
        feedEl.unreadAfterKey = 'compact-replied';
        thFeed.items = [...thMap.keys()];
        await new Promise((r) => setTimeout(r, 60));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        // Inject visible reaction chip into full-rx header after <imp-message> connectedCallback.
        for (const root of [feedSec, threadAside]) {
          const hd = root.querySelector('[data-v="full-rx"] .imp-message-header');
          if (hd) {
            const rx = document.createElement('span');
            rx.className = 'swarm-reactions'; rx.dataset.empty = 'false';
            const chip = document.createElement('button');
            chip.type = 'button'; chip.className = 'swarm-rx-chip'; chip.textContent = '+1 2';
            rx.appendChild(chip);
            hd.appendChild(rx);
          }
        }
        feedEl.scrollerElement.scrollTop = 0;
        thFeed.scrollerElement.scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        window.__t412 = { host, feedSec, threadAside, feedEl, thFeed, soloMd, drw, loader, ac };
      })()`);

      interface StageSnap {
        alignDiffs: string[];
        mentionIssues: string[];
        rowActionIssues: string[];
        overflows: string[];
        hitIssues: string[];
        metrics: Record<string, number>;
      }
      const probeStage = (dir: 'ltr' | 'rtl', density: number, textScale: number, showThread: boolean, coarse: boolean) =>
        cdp!.eval<StageSnap>(`(async () => {
          const html = document.documentElement;
          html.dir = ${JSON.stringify(dir)};
          html.style.setProperty('--imp-density', ${JSON.stringify(String(density))});
          html.style.setProperty('--imp-text-scale', ${JSON.stringify(String(textScale))});
          const { host, feedSec, threadAside, feedEl, thFeed, soloMd, drw, loader } = window.__t412;
          host.style.blockSize = '3200px';
          threadAside.hidden = ${!showThread};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          feedEl.scrollerElement.scrollTop = 0;
          if (${showThread}) thFeed.scrollerElement.scrollTop = 0;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

          const rtl = ${JSON.stringify(dir)} === 'rtl';
          const startOf = (el, row) => {
            const er = el.getBoundingClientRect(), rr = row.getBoundingClientRect();
            return rtl ? rr.right - er.right : er.left - rr.left;
          };
          const alignDiffs = [], mentionIssues = [], rowActionIssues = [], overflows = [], hitIssues = [];
          const hitBox = (el) => {
            const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
            let l = r.left, t = r.top, ri = r.right, b = r.bottom;
            for (const w of ['::before', '::after']) {
              const ps = getComputedStyle(el, w);
              if (!ps || ps.content === 'none' || ps.content === 'normal' || ps.position !== 'absolute' || ps.pointerEvents === 'none') continue;
              const pw = parseFloat(ps.width), ph = parseFloat(ps.height);
              if (!(pw > 0 && ph > 0)) continue;
              let cb = el;
              if (cs.position === 'static') {
                cb = el.parentElement;
                while (cb && cb !== html && getComputedStyle(cb).position === 'static') cb = cb.parentElement;
              }
              const cr0 = cb.getBoundingClientRect(), ccs = getComputedStyle(cb);
              let pl = cr0.left + (parseFloat(ccs.borderLeftWidth) || 0) + (parseFloat(ps.left) || 0);
              let pt = cr0.top + (parseFloat(ccs.borderTopWidth) || 0) + (parseFloat(ps.top) || 0);
              let pr = pl + pw, pb = pt + ph;
              let sx = false, sy = false;
              for (let cur = cb; cur && cur !== html && (!sx || !sy); cur = cur.parentElement) {
                const ocs = getComputedStyle(cur);
                if (/^(auto|scroll|overlay)$/.test(ocs.overflowX)) sx = true;
                if (/^(auto|scroll|overlay)$/.test(ocs.overflowY)) sy = true;
                const cr = cur.getBoundingClientRect();
                if (!sx && /^(hidden|clip)$/.test(ocs.overflowX)) { pl = Math.max(pl, cr.left); pr = Math.min(pr, cr.right); }
                if (!sy && /^(hidden|clip)$/.test(ocs.overflowY)) { pt = Math.max(pt, cr.top); pb = Math.min(pb, cr.bottom); }
              }
              l = Math.min(l, pl); t = Math.min(t, pt); ri = Math.max(ri, pr); b = Math.max(b, pb);
            }
            return { l, t, r: ri, b, w: ri - l, h: b - t };
          };
          const ov = (a, b) => Math.min(a.r, b.r) - Math.max(a.l, b.l) > 0.5 && Math.min(a.b, b.b) - Math.max(a.t, b.t) > 0.5;

          const panes = ${showThread} ? [['feed', feedSec, feedEl], ['thread', threadAside, thFeed]] : [['feed', feedSec, feedEl]];
          for (const [pname, pane, fe] of panes) {
            const sc = fe.scrollerElement;
            if (sc.scrollWidth - sc.clientWidth > 0) overflows.push(pname + ':sc=' + (sc.scrollWidth - sc.clientWidth));
            const refRow = pane.querySelector('[data-v="full"]');
            const refBody = refRow.querySelector('.imp-message-body:not([hidden])');
            const refX = startOf(refBody, refRow);
            const checks = [
              ['compact1', '.swarm-msg-body'],
              ['compact2', '.swarm-msg-body'],
              ['compact-mention', '.swarm-msg-body'],
              ['compact-replied', '.swarm-msg-body'],
              ['full-mention', '.swarm-msg-body'],
              ['full-rx', '.imp-message-body:not([hidden])'],
              ['full-pw', '.imp-message-body:not([hidden])'],
              ['full-pw', '.swarm-entry-provenance'],
              ['full-pw', '.swarm-entry-waiting'],
              ['compact-pw', '.swarm-entry-provenance'],
              ['full-att', '.swarm-msg-body'],
              ['full-att', '.swarm-msg-attachments'],
              ['full-att', '.swarm-embed-frame'],
              ['full-fail', '.imp-message-body:not([hidden])'],
              ['full-fail', '.swarm-fail-bar'],
              ['compact-fail', '.swarm-msg-body'],
              ['compact-fail', '.swarm-fail-bar'],
              ['full-outbox', '.imp-message-body:not([hidden])'],
              ['full-outbox', '.swarm-outbox-bar'],
              ['audit', '.swarm-audit-text'],
              ['audit-cluster', '.swarm-audit-text'],
              ['full-prose', '.imp-message-body:not([hidden])'],
            ];
            for (const [v, sel] of checks) {
              const row = pane.querySelector('[data-v="' + v + '"]');
              const el = row?.querySelector(sel);
              if (!row || !el) { alignDiffs.push(pname + ':' + v + sel + ':missing'); continue; }
              const x = startOf(el, row);
              if (Math.abs(x - refX) > 0.5) alignDiffs.push(pname + ':' + v + sel + '=' + x.toFixed(1) + '!=' + refX.toFixed(1));
              if (row.scrollWidth - row.clientWidth > 0) overflows.push(pname + ':' + v + '=' + (row.scrollWidth - row.clientWidth));
            }

            // Unread-mention ::before '@' stays inside row and clear of avatar and body.
            for (const v of ['full-mention', 'compact-mention']) {
              const row = pane.querySelector('[data-v="' + v + '"]');
              const rr = row.getBoundingClientRect();
              const ps = getComputedStyle(row, '::before');
              const pl = rr.left + (parseFloat(ps.left) || 0);
              const pt = rr.top + (parseFloat(ps.top) || 0);
              const pw = parseFloat(ps.width) || 0, ph = parseFloat(ps.height) || 0;
              const mb = { l: pl, t: pt, r: pl + pw, b: pt + ph };
              if (mb.l < rr.left + 1 || mb.r > rr.right - 1 || mb.t < rr.top + 1 || mb.b > rr.bottom - 1) {
                mentionIssues.push(pname + ':' + v + ':clip(' + Math.round(mb.l - rr.left) + ',' + Math.round(mb.t - rr.top) + ',' + Math.round(rr.bottom - mb.b) + ')');
              }
              const av = row.querySelector('.imp-message-avatar');
              if (av) {
                const ar = av.getBoundingClientRect();
                if (ov(mb, { l: ar.left, t: ar.top, r: ar.right, b: ar.bottom })) mentionIssues.push(pname + ':' + v + ':hits-avatar');
              }
              const bd = row.querySelector('.swarm-msg-body').getBoundingClientRect();
              if (ov(mb, { l: bd.left, t: bd.top, r: bd.right, b: bd.bottom })) mentionIssues.push(pname + ':' + v + ':hits-body');
            }

            // Hover toolbar clearance on fine pointer.
            if (!${coarse}) {
              for (const v of ['full', 'full-mention']) {
                const row = pane.querySelector('[data-v="' + v + '"]');
                const tb = row.querySelector('.swarm-row-actions').getBoundingClientRect();
                const rr = row.getBoundingClientRect();
                if (tb.left < rr.left - 0.5 || tb.right > rr.right + 0.5) rowActionIssues.push(pname + ':' + v + ':clip');
                const act = row.querySelector('.swarm-entry-actions');
                if (act) {
                  const ar = act.getBoundingClientRect();
                  if (ov({ l: tb.left, t: tb.top, r: tb.right, b: tb.bottom }, { l: ar.left, t: ar.top, r: ar.right, b: ar.bottom })) {
                    rowActionIssues.push(pname + ':' + v + ':hits-actions');
                  }
                }
              }
            } else {
              // Coarse hit boxes >= 44x44 (stacked 24px message chips keep >= 44px width and split the
              // shared vertical edge at/inside the gap midpoint) and non-overlapping.
              const sels = 'button[data-part="avatar-btn"], button.imp-message-author, .swarm-entry-actions > imp-button, .swarm-prov-pill, .swarm-wait-action, .swarm-wait-clear';
              for (const v of ['full', 'full-mention', 'full-pw', 'compact-pw', 'compact1', 'compact2', 'compact-replied', 'full-fail']) {
                const row = pane.querySelector('[data-v="' + v + '"]');
                if (v === 'full-pw' && !row.querySelector('.swarm-wait-action')) hitIssues.push(pname + ':full-pw:missing-wait-action');
                const ctrls = [...row.querySelectorAll(sels)].map((el) => ({ el, name: el.className || el.dataset.part, box: hitBox(el) }));
                for (const c of ctrls) {
                  const stacked = v === 'full-pw' && c.el.matches('.swarm-prov-pill, .swarm-wait-action, .swarm-wait-clear');
                  const minH = stacked ? (c.el.matches('.swarm-prov-pill') ? 32 : 24) : 44;
                  if (c.box.w + 0.5 < 44 || c.box.h + 0.5 < minH) hitIssues.push(pname + ':' + v + ':' + c.name + '=' + c.box.w.toFixed(1) + 'x' + c.box.h.toFixed(1));
                }
                for (let i = 0; i < ctrls.length; i++) {
                  for (let j = i + 1; j < ctrls.length; j++) {
                    if (ov(ctrls[i].box, ctrls[j].box)) hitIssues.push(pname + ':' + v + ':ov(' + ctrls[i].name + ',' + ctrls[j].name + ')');
                  }
                }
              }
              const cl = pane.querySelector('[data-v="audit-cluster"]').getBoundingClientRect();
              if (cl.height + 0.5 < 44) hitIssues.push(pname + ':audit-cluster=' + cl.height.toFixed(1));
              const seq = ['full', 'compact1', 'compact2', 'compact-mention', 'compact-replied', 'full-mention']
                .map((v) => ({ v, el: pane.querySelector('[data-v="' + v + '"] .swarm-entry-actions > imp-button') }))
                .filter((x) => x.el)
                .map((x) => ({ v: x.v, box: hitBox(x.el) }));
              for (let i = 1; i < seq.length; i++) {
                if (ov(seq[i - 1].box, seq[i].box)) hitIssues.push(pname + ':adj(' + seq[i - 1].v + ',' + seq[i].v + ')');
              }
            }
          }
          if (html.scrollWidth - html.clientWidth > 0) overflows.push('doc=' + (html.scrollWidth - html.clientWidth));

          const fpMd = feedSec.querySelector('[data-v="full-prose"] imp-markdown');
          const fpPs = fpMd.querySelectorAll(':scope > p');
          const fpH3 = fpMd.querySelector(':scope > h3');
          const fpLis = fpMd.querySelectorAll('li');
          const fpCb = fpMd.querySelector(':scope > imp-code-block');
          const fpTd = fpMd.querySelector('td');
          const cpPs = feedSec.querySelectorAll('[data-v="compact-prose"] imp-markdown > p');
          const soloPs = soloMd.querySelectorAll(':scope > p');
          const soloH3 = soloMd.querySelector(':scope > h3');
          const fpw = feedSec.querySelector('[data-v="full-pw"]');
          const fpwBody = fpw.querySelector('.imp-message-body:not([hidden])');
          const fpwProv = fpw.querySelector('.swarm-prov-pill');
          const thC1 = threadAside.querySelector('[data-v="compact1"] .swarm-msg-body');
          const thC2 = threadAside.querySelector('[data-v="compact2"] .swarm-msg-body');
          const thHdrCs = getComputedStyle(threadAside.querySelector('.swarm-thread-header'));
          const thDivCs = getComputedStyle(threadAside.querySelector('[data-v="divider"]'));
          const thProvCs = getComputedStyle(threadAside.querySelector('.swarm-thread-provenance'));
          const unread = feedSec.querySelector('.imp-feed-unread');
          const actEl = threadAside.querySelector('.swarm-thread-activity');
          const actDet = actEl.querySelector('.swarm-activity-details');
          const sk = loader.el.querySelector('imp-skeleton');
          const f1 = feedSec.querySelector('[data-v="full"]');
          const f1Av = f1.querySelector('.imp-message-avatar');
          return {
            alignDiffs, mentionIssues, rowActionIssues, overflows, hitIssues,
            metrics: {
              fullH: f1.getBoundingClientRect().height,
              fullPadT: parseFloat(getComputedStyle(f1).paddingTop),
              inlineStart: startOf(f1Av, f1),
              bodyStart: startOf(f1.querySelector('.imp-message-body:not([hidden])'), f1),
              compactGapThread: ${showThread} && thC1 && thC2 ? thC2.getBoundingClientRect().top - thC1.getBoundingClientRect().bottom : -1,
              compactPadT: parseFloat(getComputedStyle(feedSec.querySelector('[data-v="compact1"]')).paddingTop),
              provGap: fpwProv.getBoundingClientRect().top - fpwBody.getBoundingClientRect().bottom,
              provH: fpwProv.getBoundingClientRect().height,
              msgBodyGap: parseFloat(getComputedStyle(feedSec.querySelector('[data-v="full-att"] .swarm-msg-body')).rowGap),
              attGap: parseFloat(getComputedStyle(feedSec.querySelector('[data-v="full-att"] .swarm-msg-attachments')).columnGap),
              rxGap: parseFloat(getComputedStyle(feedSec.querySelector('[data-v="full-rx"] .swarm-reactions')).columnGap),
              stripPadT: parseFloat(getComputedStyle(feedSec.querySelector('.swarm-feed-strip')).paddingTop),
              unreadPadT: unread ? parseFloat(getComputedStyle(unread).paddingTop) : -1,
              thW: ${showThread} ? threadAside.getBoundingClientRect().width : -1,
              thHdrPadT: parseFloat(thHdrCs.paddingTop),
              thHdrPadX: parseFloat(thHdrCs.paddingInlineStart),
              thDivPadT: parseFloat(thDivCs.paddingTop),
              thDivPadX: parseFloat(thDivCs.paddingInlineStart),
              thProvPadX: parseFloat(thProvCs.paddingInlineStart),
              actGap: parseFloat(getComputedStyle(actEl).rowGap),
              actDetPad: parseFloat(getComputedStyle(actDet).paddingTop),
              actDetGap: parseFloat(getComputedStyle(actDet).rowGap),
              chListGap: parseFloat(getComputedStyle(drw.querySelector('.swarm-channel-list')).rowGap),
              chLblPadT: parseFloat(getComputedStyle(drw.querySelector('.swarm-channel-group-label')).paddingTop),
              chRowPadS: parseFloat(getComputedStyle(drw.querySelector('imp-row')).paddingInlineStart),
              skelH: sk ? sk.getBoundingClientRect().height : -1,
              loaderGap: parseFloat(getComputedStyle(loader.el).rowGap),
              loaderPad: parseFloat(getComputedStyle(loader.el).paddingTop),
              proseFs: parseFloat(getComputedStyle(fpMd).fontSize),
              proseLh: parseFloat(getComputedStyle(fpMd).lineHeight),
              prosePGap: parseFloat(getComputedStyle(fpPs[1]).marginTop),
              proseH3Gap: parseFloat(getComputedStyle(fpH3).marginTop),
              proseLiGap: parseFloat(getComputedStyle(fpLis[1]).marginTop),
              proseCbGap: parseFloat(getComputedStyle(fpCb).marginTop),
              proseTdPadT: parseFloat(getComputedStyle(fpTd).paddingTop),
              compactPGap: parseFloat(getComputedStyle(cpPs[1]).marginTop),
              soloPGap: parseFloat(getComputedStyle(soloPs[1]).marginTop),
              soloH3Gap: parseFloat(getComputedStyle(soloH3).marginTop),
            },
          };
        })()`);

      const base1440 = await probeStage('ltr', 1, 1, true, false);
      await cdp!.eval(`(() => { window.__t412.host.style.blockSize = '100%'; })()`);
      await waitFrames(cdp!, 3);
      await cdp!.eval(`(() => {
        const s = window.__t412;
        s.feedEl.scrollToItem(0, { align: 'start' });
        s.thFeed.scrollToItem(0, { align: 'start' });
      })()`);
      await waitFrames(cdp!, 2);
      await maybeShot(cdp!, 't412-stage-1440x900-light');
      await cdp!.eval(`(() => {
        const s = window.__t412;
        s.feedEl.scrollerElement.scrollTop = s.feedEl.scrollerElement.scrollHeight;
        s.thFeed.scrollerElement.scrollTop = s.thFeed.scrollerElement.scrollHeight;
      })()`);
      await waitFrames(cdp!, 2);
      await maybeShot(cdp!, 't412-stage-1440x900-bottom');
      const d085 = await probeStage('ltr', 0.85, 1, true, false);
      const d115 = await probeStage('ltr', 1.15, 1, true, false);
      t.diagnostic(`TASK412_LIVE=${JSON.stringify(liveMetrics)}`);
      t.diagnostic(`TASK412_HOVER=${JSON.stringify(hoverBg)}`);
      t.diagnostic(`TASK412_STAGE_1440=${JSON.stringify(base1440.metrics)}`);
      t.diagnostic(`TASK412_DENSITY=${JSON.stringify({
        d085: { fullH: d085.metrics['fullH'], padT: d085.metrics['fullPadT'], inline: d085.metrics['inlineStart'], body: d085.metrics['bodyStart'] },
        d100: { fullH: base1440.metrics['fullH'], padT: base1440.metrics['fullPadT'], inline: base1440.metrics['inlineStart'], body: base1440.metrics['bodyStart'] },
        d115: { fullH: d115.metrics['fullH'], padT: d115.metrics['fullPadT'], inline: d115.metrics['inlineStart'], body: d115.metrics['bodyStart'] },
      })}`);

      const stageFailures: string[] = [];
      const collect = (tag: string, s: StageSnap) => {
        if (s.alignDiffs.length) stageFailures.push(`${tag} align: ${s.alignDiffs.join('; ')}`);
        if (s.mentionIssues.length) stageFailures.push(`${tag} mention: ${s.mentionIssues.join('; ')}`);
        if (s.rowActionIssues.length) stageFailures.push(`${tag} rowActions: ${s.rowActionIssues.join('; ')}`);
        if (s.overflows.length) stageFailures.push(`${tag} overflow: ${s.overflows.join('; ')}`);
        if (s.hitIssues.length) stageFailures.push(`${tag} hit: ${s.hitIssues.join('; ')}`);
      };
      collect('1440/ltr/1/1', base1440);
      collect('1440/ltr/0.85/1', d085);
      collect('1440/ltr/1.15/1', d115);

      for (const [w, h, coarse, showThread] of [
        [1440, 900, false, true],
        [1024, 768, false, true],
        [443, 862, true, false],
        [375, 812, true, false],
      ] as const) {
        await setViewport(cdp!, w, h, coarse);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const [d, ts] of [[1, 1], [0.85, 1], [1.15, 1], [1, 1.25]] as const) {
            if (w === 1440 && dir === 'ltr' && ts === 1) continue;
            collect(`${w}/${dir}/${d}/${ts}`, await probeStage(dir, d, ts, showThread, coarse));
          }
        }
        if (w === 443) {
          await cdp!.eval(`(() => { const el = document.documentElement; el.dataset.theme = 'terminal-one-dark'; el.dataset.scheme = 'dark'; el.style.colorScheme = 'dark'; })()`);
          await probeStage('ltr', 1, 1, false, true);
          await maybeShot(cdp!, 't412-stage-443x862-dark');
          await cdp!.eval(`(() => { const el = document.documentElement; el.dataset.theme = 'warm-paper'; el.dataset.scheme = 'light'; el.style.colorScheme = 'light'; })()`);
        }
        if (w === 375) {
          await probeStage('rtl', 1, 1, false, true);
          await maybeShot(cdp!, 't412-stage-375x812-rtl');
        }
      }

      // Forced-colors outline/border check on unread-mention and action pill + reduced-motion (media & data-motion=reduce).
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'forced-colors', value: 'active' },
          { name: 'prefers-reduced-motion', value: 'reduce' },
        ],
      });
      await waitFrames(cdp!, 2);
      const fc = await cdp!.eval<{ mentOutlineW: number; actBorderW: number; failBorderW: number; badgeBorderVis: boolean; statusAnimMq: string; actTransMq: string; initMotion: string | null }>(`(() => {
        const html = document.documentElement;
        const initMotion = html.getAttribute('data-motion');
        html.removeAttribute('data-motion');
        const fm = document.querySelector('#t412-feed [data-v="full-mention"]');
        const act = fm.querySelector('.swarm-entry-actions');
        const mb = fm.querySelector('.swarm-reply-mention');
        const ff = document.querySelector('#t412-feed [data-v="full-fail"] > imp-message');
        const st = document.querySelector('#t412-feed [data-v="compact-replied"] .swarm-entry-status');
        const out = {
          mentOutlineW: parseFloat(getComputedStyle(fm).outlineWidth) || 0,
          actBorderW: parseFloat(getComputedStyle(act).borderTopWidth) || 0,
          failBorderW: parseFloat(getComputedStyle(ff).borderInlineStartWidth) || 0,
          badgeBorderVis: Boolean(mb && parseFloat(getComputedStyle(mb).borderTopWidth) >= 1 && getComputedStyle(mb).borderTopColor !== 'rgba(0, 0, 0, 0)'),
          statusAnimMq: st ? getComputedStyle(st, '::before').animationName : 'missing',
          actTransMq: getComputedStyle(act).transitionProperty,
          initMotion,
        };
        if (initMotion !== null) html.setAttribute('data-motion', initMotion);
        return out;
      })()`);
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      await waitFrames(cdp!, 2);
      const rmAttr = await cdp!.eval<{ statusAnim: string; actTrans: string }>(`(() => {
        const html = document.documentElement;
        const prev = html.getAttribute('data-motion');
        html.setAttribute('data-motion', 'reduce');
        const act = document.querySelector('#t412-feed [data-v="full-mention"] .swarm-entry-actions');
        const st = document.querySelector('#t412-feed [data-v="compact-replied"] .swarm-entry-status');
        const out = {
          statusAnim: st ? getComputedStyle(st, '::before').animationName : 'missing',
          actTrans: getComputedStyle(act).transitionProperty,
        };
        if (prev === null) html.removeAttribute('data-motion'); else html.setAttribute('data-motion', prev);
        return out;
      })()`);

      // Cleanup stage & restore viewport/root attributes.
      await cdp!.eval(`(() => {
        const s = window.__t412;
        if (s) { s.ac.abort(); s.host.remove(); s.soloMd.remove(); s.drw.remove(); s.loader.el.remove(); delete window.__t412; }
        const html = document.documentElement;
        html.dir = 'ltr';
        html.style.removeProperty('--imp-density');
        html.style.removeProperty('--imp-text-scale');
      })()`);
      await setViewport(cdp!, 1440, 900, false);

      // Assert tightened yet balanced live spacing.
      for (const key of ['375x812', '443x862', '1024x768', '1440x900'] as const) {
        const m = liveMetrics[key] as Record<string, number>;
        assert.ok(Math.abs(m['inlineStart']! - 12) <= 0.5 && Math.abs(m['inlineEnd']! - 12) <= 0.5, `${key}: 12px inline gutter (${m['inlineStart']}/${m['inlineEnd']})`);
        assert.equal(m['entryPadT'], 6, `${key}: entryPadT`);
        assert.equal(m['entryPadB'], 6, `${key}: entryPadB`);
        assert.equal(m['imPadT'], 0, `${key}: inner imp-message padT`);
        assert.equal(m['imPadB'], 0, `${key}: inner imp-message padB`);
        assert.ok(Math.abs(m['avatarGap']! - 8) <= 0.5, `${key}: 8px avatar gap (${m['avatarGap']})`);
        assert.equal(m['rowGap'], 2, `${key}: 2px header-to-body gap`);
        assert.ok(m['fullToFullGap']! >= 10 && m['fullToFullGap']! <= 14, `${key}: balanced full-to-full gap (${m['fullToFullGap']})`);
        assert.ok(m['actH']! >= 22 && m['actH']! <= 26.5 && m['barH']! <= 24.5, `${key}: compact pill (${m['actH']}/${m['barH']})`);
        assert.equal(m['logPadT'], 4, `${key}: logPadT`);
        assert.equal((liveMetrics[key] as Record<string, string>)['feedBarPad'], '4px 12px', `${key}: feedBarPad`);
        assert.ok(m['docOv']! <= 0 && m['feedOv']! <= 0, `${key}: overflow ${m['docOv']}/${m['feedOv']}`);
      }
      assert.equal(hoverBg.entryHovered && hoverBg.imHovered, true, `hover active: ${JSON.stringify(hoverBg)}`);
      assert.notEqual(hoverBg.entryBg, 'rgba(0, 0, 0, 0)', `outer entry should tint on hover: ${JSON.stringify(hoverBg)}`);
      assert.equal(hoverBg.imBg, 'rgba(0, 0, 0, 0)', `inner imp-message must not double-tint on hover: ${JSON.stringify(hoverBg)}`);
      assert.equal(hoverBg.imCascadeBg, 'rgba(0, 0, 0, 0)', `inner imp-message must suppress @layer components :hover tint: ${JSON.stringify(hoverBg)}`);

      const bm = base1440.metrics;
      assert.ok(Math.abs(bm['bodyStart']! - 44) <= 0.5, `bodyStart=${bm['bodyStart']}`);
      assert.ok(bm['compactGapThread']! >= 2 && bm['compactGapThread']! <= 4.5, `compactGapThread=${bm['compactGapThread']}`);
      assert.equal(bm['compactPadT'], 2, 'compactPadT');
      assert.ok(Math.abs(bm['provGap']! - 4) <= 0.5 && Math.abs(bm['provH']! - 24) <= 0.5, `prov gap/h=${bm['provGap']}/${bm['provH']}`);
      assert.equal(bm['msgBodyGap'], 4, 'msgBodyGap');
      assert.equal(bm['attGap'], 4, 'attGap');
      assert.equal(bm['rxGap'], 2, 'rxGap');
      assert.equal(bm['stripPadT'], 2, 'stripPadT');
      assert.equal(bm['unreadPadT'], 2, 'unreadPadT');
      assert.ok(Math.abs(bm['thW']! - 360) <= 0.5, `22.5rem thread width=${bm['thW']}`);
      assert.equal(bm['thHdrPadT'], 2, 'thHdrPadT');
      assert.equal(bm['thHdrPadX'], 12, 'thHdrPadX');
      assert.equal(bm['thDivPadT'], 4, 'thDivPadT');
      assert.equal(bm['thDivPadX'], 12, 'thDivPadX');
      assert.equal(bm['thProvPadX'], 12, 'thProvPadX');
      assert.equal(bm['actGap'], 4, 'actGap');
      assert.equal(bm['actDetPad'], 8, 'actDetPad');
      assert.equal(bm['actDetGap'], 8, 'actDetGap');
      assert.equal(bm['chListGap'], 8, 'chListGap');
      assert.equal(bm['chLblPadT'], 2, 'chLblPadT');
      assert.equal(bm['chRowPadS'], 8, 'chRowPadS');
      assert.equal(bm['skelH'], 48, 'skelH');
      assert.equal(bm['loaderGap'], 8, 'loaderGap');
      assert.equal(bm['loaderPad'], 12, 'loaderPad');
      assert.ok(bm['proseFs']! >= 14, `readable prose font-size=${bm['proseFs']}`);
      assert.ok(bm['proseLh']! / bm['proseFs']! >= 1.4 && bm['proseLh']! / bm['proseFs']! <= 1.46, `prose lh=${bm['proseLh']}/${bm['proseFs']}`);
      assert.equal(bm['prosePGap'], 6, 'prosePGap');
      assert.equal(bm['compactPGap'], 6, 'compactPGap');
      assert.equal(bm['proseH3Gap'], 10, 'proseH3Gap');
      assert.equal(bm['proseLiGap'], 2, 'proseLiGap');
      assert.equal(bm['proseCbGap'], 8, 'proseCbGap');
      assert.equal(bm['proseTdPadT'], 4, 'proseTdPadT');
      // Standalone <imp-markdown> docs outside Chat stay untouched.
      assert.equal(bm['soloPGap'], 8, 'soloPGap');
      assert.equal(bm['soloH3Gap'], 16, 'soloH3Gap');
      // Density scaling stays strictly monotonic on fine pointer.
      assert.ok(d085.metrics['fullH']! < bm['fullH']! && bm['fullH']! < d115.metrics['fullH']!, 'fullH scales with --imp-density');
      assert.ok(d085.metrics['inlineStart']! < bm['inlineStart']! && bm['inlineStart']! < d115.metrics['inlineStart']!, 'inlineStart scales with --imp-density');
      assert.ok(d085.metrics['bodyStart']! < bm['bodyStart']! && bm['bodyStart']! < d115.metrics['bodyStart']!, 'bodyStart scales with --imp-density');
      assert.ok(
        fc.mentOutlineW >= 2 && fc.actBorderW >= 1 && fc.failBorderW >= 2 && fc.badgeBorderVis
          && fc.statusAnimMq === 'none' && fc.actTransMq === 'none'
          && rmAttr.statusAnim === 'none' && rmAttr.actTrans === 'none',
        `forced-colors/reduced-motion: ${JSON.stringify({ fc, rmAttr })}`,
      );
      assert.deepEqual(liveFailures, [], `live failures:\n${liveFailures.join('\n')}`);
      assert.deepEqual(stageFailures, [], `stage failures:\n${stageFailures.join('\n')}`);
      assert.deepEqual(errors.slice(errBefore), [], `page/console errors: ${JSON.stringify(errors.slice(errBefore))}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('keeps coarse message chip spacing tight, ordered, and hit-isolated across viewports, densities, and scales', async (t) => {
      const errBefore = errors.length;
      await setViewport(cdp!, 443, 862, true);
      await cdp!.send('Page.navigate', { url: `${origin}/` });
      for (let i = 0; i < 200; i++) {
        const ok = await cdp!
          .eval<boolean>('Boolean(window.__t6342 && document.querySelector(\'#pane-chat [data-message-id="msg-many"] .swarm-reply-bar\'))')
          .catch(() => false);
        if (ok) break;
        await new Promise((r) => setTimeout(r, 50));
      }
      await waitFrames(cdp!, 3);

      const setup = await cdp!.eval<{
        wpOrder: string[];
        pwOrder: string[];
        focusKept: boolean;
      }>(`(async () => {
        const { renderStreamRow, ensureMessageComponents } = await import('@plugin/swarm/message_body.js');
        const { applyEntryProvenance, createThreadProvenanceBar } = await import('@plugin/swarm/provenance.js');
        const { applyEntryWaiting } = await import('@plugin/swarm/waiting.js');
        const { defineFeed } = await import('@imp/components/feed.js');
        ensureMessageComponents();
        defineFeed();

        const ac = new AbortController();
        const now = Date.UTC(2026, 11, 26, 19, 0, 0);
        const hits = [];
        const mkMsg = (id, author, body, extra = {}) => ({
          id, seq: 1, createdAt: now, updatedAt: now, version: 1,
          author, authorKind: author === 'lead' ? 'agent' : 'human',
          body, status: 'sent', pending: false, tainted: false,
          tags: ['message'], mentions: [], about: [], cites: [], attachments: [],
          replyCount: 0, replyAuthors: [], lastReplyAt: null, rootId: null,
          ...extra,
        });
        const hooks = {
          signal: ac.signal,
          getKnowledge: () => new Map(),
          onOpenThread: () => {},
          onOpenProfile: () => {},
          getProfileContext: () => ({ selfId: 'alex' }),
        };
        const linkOpts = {
          onOpenAgent: (id) => hits.push('agent:' + id),
          onOpenProfile: (p) => hits.push('profile:' + (p?.id ?? '')),
        };
        const rwMe = (nid) => ({
          key: 'me',
          target: { kind: 'human', id: 'alex', wait_target: 'human:alex' },
          targets: [{ kind: 'human', id: 'alex', wait_target: 'human:alex' }],
          isMe: true,
          sources: [{ nodeId: nid, kind: 'message', version: 1, waitTarget: 'human:alex' }],
        });
        const rwAgent = {
          key: 'agent:worker-alpha',
          target: { kind: 'agent', id: 'worker-alpha', wait_target: 'agent:worker-alpha' },
          targets: [{ kind: 'agent', id: 'worker-alpha', wait_target: 'agent:worker-alpha' }],
          isMe: false,
          sources: [{ nodeId: 'fpwa', kind: 'message', version: 1, waitTarget: 'agent:worker-alpha' }],
        };
        const rwMulti = [
          { key: 'human:bob', target: { kind: 'human', id: 'bob', wait_target: 'human:bob' }, targets: [], isMe: false, sources: [] },
          { key: 'agent:alex', target: { kind: 'agent', id: 'alex', wait_target: 'agent:alex' }, targets: [], isMe: false, sources: [] },
          { key: 'role:lead', target: { kind: 'role', id: 'lead', wait_target: 'role:lead' }, targets: [], isMe: false, sources: [] },
        ];
        const rwLong = {
          key: 'agent:long',
          target: { kind: 'agent', id: 'worker-with-a-very-long-principal-name-that-truncates-cleanly-on-mobile', wait_target: 'agent:long' },
          targets: [],
          isMe: false,
          sources: [],
        };
        const mkRow = (id, body, compact, extra = {}) => {
          const el = renderStreamRow(document, { kind: 'message', key: id, message: mkMsg(id, 'alex', body, extra), compact }, hooks, { inThread: false, nowMs: now });
          el.dataset.v = id;
          return el;
        };
        const rep = { replyCount: 2, replyAuthors: ['lead'], lastReplyAt: now };

        const fullPw = mkRow('full-pw', 'Row with provenance and waiting.', false, rep);
        applyEntryProvenance(fullPw, [{ id: 't-1', kind: 'task', title: 'Tighten chat spacing cleanly', status: 'in_progress' }], () => hits.push('prov:full-pw'));
        applyEntryWaiting(fullPw, [rwMe('full-pw')], () => hits.push('clear:full-pw'), linkOpts, { onActivate: () => hits.push('act:full-pw') }, 'full-pw');

        const fullProv = mkRow('full-prov', 'Single provenance chip row.', false, rep);
        applyEntryProvenance(fullProv, [{ id: 't-2', kind: 'task', title: 'Tighten chat spacing cleanly', status: 'done' }], () => hits.push('prov:full-prov'));

        const fullWait = mkRow('full-wait', 'Single waiting chip row.', false, rep);
        applyEntryWaiting(fullWait, [rwMe('full-wait')], () => hits.push('clear:full-wait'), linkOpts, { onActivate: () => hits.push('act:full-wait') }, 'full-wait');

        const fullWp = mkRow('full-wp', 'Waiting hydrated before provenance.', false, rep);
        applyEntryWaiting(fullWp, [rwMe('full-wp')], () => hits.push('clear:full-wp'), linkOpts, { onActivate: () => hits.push('act:full-wp') }, 'full-wp');

        const fullPwAgent = mkRow('full-pw-agent', 'Stacked status and agent wait.', false, rep);
        applyEntryProvenance(fullPwAgent, [{ id: 't-3', kind: 'task', title: 'Keep read cache synced', status: 'in_progress' }], () => hits.push('prov:agent'));
        applyEntryWaiting(fullPwAgent, [rwAgent], () => hits.push('clear:agent'), linkOpts, undefined, 'full-pw-agent');

        const compactProv = mkRow('compact-prov', 'Compact provenance row.', true);
        applyEntryProvenance(compactProv, [{ id: 't-4', kind: 'task', title: 'Follow-up task', status: 'in_progress' }], () => hits.push('prov:cprov'));

        const compactWait = mkRow('compact-wait', 'Compact waiting row.', true);
        applyEntryWaiting(compactWait, [rwMe('compact-wait')], () => hits.push('clear:cwait'), linkOpts, { onActivate: () => hits.push('act:cwait') }, 'compact-wait');

        const compactPw = mkRow('compact-pw', 'Compact stacked chips.', true);
        applyEntryProvenance(compactPw, [{ id: 't-5', kind: 'task', title: 'Follow-up task', status: 'in_progress' }], () => hits.push('prov:cpw'));
        applyEntryWaiting(compactPw, [rwMe('compact-pw')], () => hits.push('clear:cpw'), linkOpts, { onActivate: () => hits.push('act:cpw') }, 'compact-pw');

        const fullMulti = mkRow('full-multi', 'Three waiting chips.', false, rep);
        applyEntryWaiting(fullMulti, rwMulti, (rw) => hits.push('clear:' + rw.key), linkOpts, undefined, 'full-multi');

        const fullLong = mkRow('full-long', 'Very long waiting chip.', false, rep);
        applyEntryWaiting(fullLong, [rwLong], () => hits.push('clear:long'), linkOpts, undefined, 'full-long');

        const res1 = mkRow('res-1', 'Single waiting chip row.', false, rep);
        res1.dataset.metaReserve = '1';
        const res2 = mkRow('res-2', 'Row with provenance and waiting.', false, rep);
        res2.dataset.metaReserve = '2';

        const rows = [fullPw, fullProv, fullWait, fullWp, fullPwAgent, compactProv, compactWait, compactPw, fullMulti, fullLong, res1, res2];
        const map = new Map(rows.map((r) => [r.dataset.v, r]));

        const host = document.createElement('div');
        host.id = 'chip-stage';
        host.style.cssText = 'position:fixed;inset:0;z-index:9999;display:flex;flex-direction:column;background:var(--imp-surface-2);color:var(--imp-fg);overflow:hidden;';

        const feedSec = document.createElement('section');
        feedSec.className = 'swarm-feed';
        feedSec.style.cssText = 'flex:1 1 0;min-block-size:0;min-inline-size:0;';
        const feedEl = document.createElement('imp-feed');
        feedEl.className = 'swarm-feed-stream';
        feedEl.itemKey = (k) => k;
        feedEl.renderItem = (k) => map.get(k);
        feedEl.overscan = 40;
        feedSec.appendChild(feedEl);

        // Thread provenance strips (standalone stacked + inline inside header) with thread-waiting.
        const mkThreadBar = (title, waits) => {
          const bar = createThreadProvenanceBar(document, {
            activateRollup: () => {}, openOrigins: () => {}, openOrigin: () => {}, close: () => {}, linkOpts,
          });
          bar.update([{ id: 't-th', kind: 'task', title, status: 'in_progress' }], []);
          const tmp = document.createElement('article');
          applyEntryWaiting(tmp, waits, () => {}, linkOpts, { onActivate: () => {} }, 'th');
          const slot = document.createElement('span');
          slot.className = 'swarm-wait-list';
          slot.dataset.part = 'thread-waiting';
          for (const p of [...tmp.querySelectorAll('.swarm-wait-pill')]) slot.appendChild(p);
          bar.el.appendChild(slot);
          bar.el.dataset.hasWaiting = 'true';
          bar.el.hidden = false;
          return bar.el;
        };
        const thStrip = mkThreadBar('Keep thread provenance and waiting compact', [rwMe('th')]);
        const thAside = document.createElement('aside');
        thAside.className = 'swarm-thread';
        thAside.style.cssText = 'flex:none;inline-size:100%;block-size:auto;min-inline-size:0;border:0;';
        const thHdr = document.createElement('header');
        thHdr.className = 'swarm-thread-header';
        thHdr.append(
          Object.assign(document.createElement('h2'), { className: 'swarm-thread-title', textContent: 'Thread' }),
          mkThreadBar('Inline header status', [rwMe('th-h')]),
          Object.assign(document.createElement('span'), { className: 'swarm-thread-count', textContent: '2' }),
        );
        thAside.append(thHdr, thStrip);

        host.append(feedSec, thAside);
        document.body.appendChild(host);
        feedEl.items = rows.map((r) => r.dataset.v);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        // Hydrate provenance AFTER waiting while .swarm-wait-action holds focus.
        feedEl.scrollToItem('full-wp', { align: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const wpAct = fullWp.querySelector('.swarm-wait-action');
        wpAct.focus();
        applyEntryProvenance(fullWp, [{ id: 't-wp', kind: 'task', title: 'Sync background updates cleanly', status: 'in_progress' }], () => hits.push('prov:full-wp'));
        const focusKept = document.activeElement === wpAct;
        const orderOf = (art) => [...art.children].filter((c) => c.matches('.swarm-entry-provenance, .swarm-entry-waiting')).map((c) => c.className);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        window.__chipStage = { ac, host, feedSec, feedEl, thAside, thHdr, thStrip, hits, keys: rows.map((r) => r.dataset.v) };
        return { wpOrder: orderOf(fullWp), pwOrder: orderOf(fullPw), focusKept };
      })()`);

      const failures: string[] = [];
      let sample443: Record<string, number> = {};
      for (const [w, h, coarse] of [
        [375, 812, true],
        [443, 862, true],
        [1440, 900, false],
      ] as const) {
        await setViewport(cdp!, w, h, coarse);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const [d, ts] of [[1, 1], [0.85, 1], [1.15, 1], [1, 1.25]] as const) {
            const snap = await cdp!.eval<{ issues: string[]; metrics: Record<string, number> }>(`(async () => {
              const { feedSec, feedEl, thHdr, thStrip } = window.__chipStage;
              const html = document.documentElement;
              html.dir = ${JSON.stringify(dir)};
              html.style.setProperty('--imp-density', ${JSON.stringify(String(d))});
              html.style.setProperty('--imp-text-scale', ${JSON.stringify(String(ts))});
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

              const issues = [];
              const sc = feedEl.scrollerElement;
              const near = (a, b, tol = 0.5) => Math.abs(a - b) <= tol;
              const ov = (a, b) => Math.min(a.r, b.r) - Math.max(a.l, b.l) > 0.5 && Math.min(a.b, b.b) - Math.max(a.t, b.t) > 0.5;
              const hitBox = (el) => {
                const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
                let l = r.left, t = r.top, ri = r.right, b = r.bottom;
                for (const psName of ['::before', '::after']) {
                  const ps = getComputedStyle(el, psName);
                  if (!ps || ps.content === 'none' || ps.content === 'normal' || ps.position !== 'absolute' || ps.pointerEvents === 'none') continue;
                  const pw = parseFloat(ps.width), ph = parseFloat(ps.height);
                  if (!(pw > 0 && ph > 0)) continue;
                  let cb = el;
                  if (cs.position === 'static') {
                    cb = el.parentElement;
                    while (cb && cb !== html && getComputedStyle(cb).position === 'static') cb = cb.parentElement;
                  }
                  const cr0 = cb.getBoundingClientRect(), ccs = getComputedStyle(cb);
                  let pl = cr0.left + (parseFloat(ccs.borderLeftWidth) || 0) + (parseFloat(ps.left) || 0);
                  let pt = cr0.top + (parseFloat(ccs.borderTopWidth) || 0) + (parseFloat(ps.top) || 0);
                  let pr = pl + pw, pb = pt + ph;
                  let sx = false, sy = false;
                  for (let cur = cb; cur && cur !== html && (!sx || !sy); cur = cur.parentElement) {
                    const ocs = getComputedStyle(cur);
                    if (/^(auto|scroll|overlay)$/.test(ocs.overflowX)) sx = true;
                    if (/^(auto|scroll|overlay)$/.test(ocs.overflowY)) sy = true;
                    const cr = cur.getBoundingClientRect();
                    if (!sx && /^(hidden|clip)$/.test(ocs.overflowX)) { pl = Math.max(pl, cr.left); pr = Math.min(pr, cr.right); }
                    if (!sy && /^(hidden|clip)$/.test(ocs.overflowY)) { pt = Math.max(pt, cr.top); pb = Math.min(pb, cr.bottom); }
                  }
                  l = Math.min(l, pl); t = Math.min(t, pt); ri = Math.max(ri, pr); b = Math.max(b, pb);
                }
                return { l, t, r: ri, b, w: ri - l, h: b - t };
              };
              const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              const mountRow = async (v) => {
                feedEl.scrollToItem(v, { align: 'center' });
                let el = feedSec.querySelector('[data-v="' + v + '"]');
                if (!el || el.parentElement?.hasAttribute('data-offscreen')) {
                  await raf();
                  feedEl.scrollToItem(v, { align: 'center' });
                  el = feedSec.querySelector('[data-v="' + v + '"]');
                }
                if (!el) throw new Error('row not mounted: ' + v);
                return el;
              };
              const checkPills = (root) => {
                for (const p of root.querySelectorAll('.swarm-wait-pill, .swarm-prov-pill')) {
                  const cs = getComputedStyle(p);
                  const mb = parseFloat(cs.marginTop) + parseFloat(cs.marginBottom);
                  if (mb > 0.1) issues.push('marginBlock:' + p.className + '=' + mb);
                  const ph = p.getBoundingClientRect().height;
                  if (!near(ph, 24)) issues.push('pillH:' + p.className + '=' + ph.toFixed(1));
                }
              };
              const bodyOf = (r) => r.querySelector('.imp-message-body:not([hidden])');

              // Zero extra margin-block, 24px painted pill height, and 0px row overflow across all rows.
              for (const k of window.__chipStage.keys) {
                const art = await mountRow(k);
                checkPills(art);
                if (art.scrollWidth - art.clientWidth > 0) issues.push(k + ':ov=' + (art.scrollWidth - art.clientWidth));
              }
              checkPills(thHdr);
              checkPills(thStrip);

              // Gaps & data-meta-reserve parity (measured while each virtualized row is mounted).
              const fpw = await mountRow('full-pw');
              const sp1 = parseFloat(getComputedStyle(fpw.querySelector('.swarm-entry-provenance')).rowGap);
              const fullPadB = parseFloat(getComputedStyle(fpw).paddingBottom);
              const fpwR = fpw.getBoundingClientRect();
              const fpwP = fpw.querySelector('.swarm-prov-pill').getBoundingClientRect();
              const fpwW = fpw.querySelector('.swarm-wait-pill').getBoundingClientRect();
              const provToWait = fpwW.top - fpwP.bottom;
              const fpwBotGap = fpwR.bottom - fpwW.bottom;
              const fullPwH = fpwR.height;

              const fullProvH = (await mountRow('full-prov')).getBoundingClientRect().height;

              const fw = await mountRow('full-wait');
              const fwR = fw.getBoundingClientRect();
              const fwW = fw.querySelector('.swarm-wait-pill').getBoundingClientRect();
              const waitBodyGap = fwW.top - bodyOf(fw).getBoundingClientRect().bottom;
              const waitBotGap = fwR.bottom - fwW.bottom;
              const fullWaitH = fwR.height;

              const fwp = await mountRow('full-wp');
              const fwpP = fwp.querySelector('.swarm-prov-pill').getBoundingClientRect();
              const fwpW = fwp.querySelector('.swarm-wait-pill').getBoundingClientRect();

              const cpw = await mountRow('compact-pw');
              const sp0h = parseFloat(getComputedStyle(cpw).rowGap);
              const compPadB = parseFloat(getComputedStyle(cpw).paddingBottom);
              const cpwR = cpw.getBoundingClientRect();
              const cpwP = cpw.querySelector('.swarm-prov-pill').getBoundingClientRect();
              const cpwW = cpw.querySelector('.swarm-wait-pill').getBoundingClientRect();
              const compGap = cpwW.top - cpwP.bottom;
              const compBotGap = cpwR.bottom - cpwW.bottom;

              if (!near(provToWait, sp1)) issues.push('full-pw:gap=' + provToWait.toFixed(1) + '!=' + sp1);
              if (!near(fwpW.top - fwpP.bottom, sp1)) issues.push('full-wp:gap=' + (fwpW.top - fwpP.bottom).toFixed(1) + '!=' + sp1);
              if (!near(waitBodyGap, sp1)) issues.push('full-wait:bodyGap=' + waitBodyGap.toFixed(1) + '!=' + sp1);
              if (!near(waitBotGap, fullPadB)) issues.push('full-wait:botGap=' + waitBotGap.toFixed(1) + '!=' + fullPadB);
              if (!near(fpwBotGap, fullPadB)) issues.push('full-pw:botGap=' + fpwBotGap.toFixed(1) + '!=' + fullPadB);
              if (!near(compGap, sp0h)) issues.push('compact-pw:gap=' + compGap.toFixed(1) + '!=' + sp0h);
              if (!near(compBotGap, compPadB)) issues.push('compact-pw:botGap=' + compBotGap.toFixed(1) + '!=' + compPadB);

              const r1Delta = fullWaitH - (await mountRow('res-1')).getBoundingClientRect().height;
              const r2Delta = fullPwH - (await mountRow('res-2')).getBoundingClientRect().height;
              if (!near(r1Delta, 0)) issues.push('reserve1Delta=' + r1Delta.toFixed(1));
              if (!near(r2Delta, 0)) issues.push('reserve2Delta=' + r2Delta.toFixed(1));

              // Wrapped multi-pill row gap.
              const mPills = [...(await mountRow('full-multi')).querySelectorAll('.swarm-wait-pill')].map((p) => p.getBoundingClientRect());
              const mTops = [...new Set(mPills.map((r) => Math.round(r.top * 2) / 2))].sort((a, b) => a - b);
              let wrapGap = -1;
              for (let i = 1; i < mTops.length; i++) {
                const prevBot = Math.max(...mPills.filter((r) => Math.abs(r.top - mTops[i - 1]) < 1).map((r) => r.bottom));
                const nextTop = Math.min(...mPills.filter((r) => Math.abs(r.top - mTops[i]) < 1).map((r) => r.top));
                wrapGap = nextTop - prevBot;
                if (!near(wrapGap, sp1)) issues.push('multi:wrapGap=' + wrapGap.toFixed(1) + '!=' + sp1);
              }

              // Horizontal overflow (including very long wait pill + clear::after in LTR/RTL).
              const fl = await mountRow('full-long'), flR = fl.getBoundingClientRect();
              if (sc.scrollWidth - sc.clientWidth > 0) issues.push('scOv=' + (sc.scrollWidth - sc.clientWidth));
              if (html.scrollWidth - html.clientWidth > 0) issues.push('docOv=' + (html.scrollWidth - html.clientWidth));
              const flClr = hitBox(fl.querySelector('.swarm-wait-clear'));
              if (flClr.l < flR.left - 0.5 || flClr.r > flR.right + 0.5) issues.push('full-long:clrOut=' + flClr.l.toFixed(1) + '..' + flClr.r.toFixed(1));

              // Thread-waiting strips (standalone + inline header).
              if (thStrip.scrollWidth - thStrip.clientWidth > 0) issues.push('thStripOv=' + (thStrip.scrollWidth - thStrip.clientWidth));
              if (thHdr.scrollWidth - thHdr.clientWidth > 0) issues.push('thHdrOv=' + (thHdr.scrollWidth - thHdr.clientWidth));
              const thInline = thHdr.querySelector('.swarm-thread-provenance');
              if (thInline.scrollWidth - thInline.clientWidth > 0) issues.push('thInlineOv=' + (thInline.scrollWidth - thInline.clientWidth));
              const thHdrH = thHdr.getBoundingClientRect().height;
              if (thHdrH > 44.5) issues.push('thHdrH=' + thHdrH.toFixed(1));
              const thSP = thStrip.querySelector('.swarm-prov-pill').getBoundingClientRect();
              const thSW = thStrip.querySelector('.swarm-wait-pill').getBoundingClientRect();
              if (thSW.top > thSP.bottom - 1 && !near(thSW.top - thSP.bottom, sp1)) {
                issues.push('thStrip:gap=' + (thSW.top - thSP.bottom).toFixed(1) + '!=' + sp1);
              }
              const thCtrls = [...thStrip.querySelectorAll('.swarm-prov-pill, .swarm-wait-action, .swarm-wait-clear')].map((el) => ({ el, b: hitBox(el) }));
              for (let i = 0; i < thCtrls.length; i++) {
                for (let j = i + 1; j < thCtrls.length; j++) {
                  if (ov(thCtrls[i].b, thCtrls[j].b)) issues.push('thStrip:ov(' + thCtrls[i].el.className + ',' + thCtrls[j].el.className + ')');
                }
              }

              if (${coarse}) {
                const sels = 'button[data-part="avatar-btn"], button.imp-message-author, .swarm-entry-actions > imp-button, .swarm-prov-pill, .swarm-wait-action, .swarm-wait-clear';
                const checkRow = async (v, mode) => {
                  const art = await mountRow(v), ar = art.getBoundingClientRect();
                  const ctrls = [...art.querySelectorAll(sels)].map((el) => ({ el, name: el.dataset.part || el.className, b: hitBox(el) }));
                  for (const c of ctrls) {
                    const isProv = c.el.matches('.swarm-prov-pill');
                    const isWait = c.el.matches('.swarm-wait-action, .swarm-wait-clear');
                    let minH = 44;
                    if (mode === 'stacked' && isProv) minH = 32;
                    else if (mode === 'stacked' && isWait) minH = v.startsWith('compact') ? 26 : 29;
                    else if (mode === 'multi' && isWait) minH = 26;
                    if (c.b.w + 0.5 < 44 || c.b.h + 0.5 < minH) {
                      issues.push(v + ':' + c.name + '=' + c.b.w.toFixed(1) + 'x' + c.b.h.toFixed(1) + '<44x' + minH);
                    }
                    if ((isProv || isWait) && mode !== 'multi' && v !== 'full-long') {
                      if (c.b.b > ar.bottom + 0.5) issues.push(v + ':' + c.name + ':pastRow=' + (c.b.b - ar.bottom).toFixed(1));
                      const mx = (c.b.l + c.b.r) / 2;
                      const matchSel = isProv ? '.swarm-prov-pill' : 'button';
                      for (const [lbl, y] of [['top', c.b.t + 1], ['mid', (c.b.t + c.b.b) / 2], ['bot', c.b.b - 1]]) {
                        const hit = document.elementFromPoint(mx, y);
                        if (hit?.closest(matchSel) !== c.el) {
                          issues.push(v + ':' + c.name + ':efp-' + lbl + '=' + (hit ? hit.tagName + '.' + hit.className + '@' + (hit.closest('article')?.dataset.v || '') : 'null'));
                        }
                      }
                    }
                  }
                  for (let i = 0; i < ctrls.length; i++) {
                    for (let j = i + 1; j < ctrls.length; j++) {
                      if (ov(ctrls[i].b, ctrls[j].b)) issues.push(v + ':ov(' + ctrls[i].name + ',' + ctrls[j].name + ')');
                    }
                  }
                  // Verify visible (overflow-clipped) a.swarm-agent-ref never overlaps any wait-clear hit box.
                  for (const a of art.querySelectorAll('.swarm-wait-pill a.swarm-agent-ref')) {
                    const ab = a.getBoundingClientRect();
                    const lbl = a.closest('.swarm-wait-label');
                    const lr = lbl ? lbl.getBoundingClientRect() : ab;
                    const aBox = { l: Math.max(ab.left, lr.left), t: Math.max(ab.top, lr.top), r: Math.min(ab.right, lr.right), b: Math.min(ab.bottom, lr.bottom) };
                    for (const c of ctrls) {
                      if (c.el.matches('.swarm-wait-clear') && ov(aBox, c.b)) issues.push(v + ':ov(agent-ref,clear)');
                    }
                    const aHit = document.elementFromPoint((aBox.l + aBox.r) / 2, (aBox.t + aBox.b) / 2);
                    if (aHit?.closest('a.swarm-agent-ref') !== a) issues.push(v + ':agentRefHit=' + (aHit?.className || 'null'));
                  }
                  if (mode === 'stacked') {
                    const pEl = art.querySelector('.swarm-prov-pill');
                    const wEl = art.querySelector('.swarm-wait-pill');
                    const clrEl = art.querySelector('.swarm-wait-clear');
                    const pr = pEl.getBoundingClientRect(), wr = wEl.getBoundingClientRect();
                    const mid = (pr.bottom + wr.top) / 2;
                    const pb = hitBox(pEl), cb = hitBox(clrEl);
                    if (pb.b > mid + 0.5) issues.push(v + ':provPastMid=' + (pb.b - mid).toFixed(1));
                    if (cb.t < mid - 0.5) issues.push(v + ':clrPastMid=' + (mid - cb.t).toFixed(1));
                    const xOv = Math.min(pr.right - 2, Math.max(pr.left + 2, (cb.l + cb.r) / 2));
                    const edgeHit = document.elementFromPoint(xOv, pr.bottom - 1);
                    if (edgeHit?.closest('.swarm-prov-pill') !== pEl) {
                      issues.push(v + ':provEdge=' + (edgeHit?.className || 'null'));
                    }
                  }
                };
                for (const v of ['full-prov', 'full-wait', 'compact-prov', 'compact-wait', 'full-long']) await checkRow(v, 'solo');
                for (const v of ['full-pw', 'full-wp', 'full-pw-agent', 'compact-pw']) await checkRow(v, 'stacked');
                await checkRow('full-multi', 'multi');
                if (${w} === 375 && mTops.length < 2) issues.push('multi:expectedWrap@375');
              }

              sc.scrollTop = 0;
              return {
                issues: [...new Set(issues)],
                metrics: {
                  sp1, sp0h, provToWait, waitBodyGap, waitBotGap, fpwBotGap, compGap, wrapGap,
                  fullPwH: +fullPwH.toFixed(1),
                  fullWaitH: +fullWaitH.toFixed(1),
                  fullProvH: +fullProvH.toFixed(1),
                  thStripH: +thStrip.getBoundingClientRect().height.toFixed(1),
                  thHdrH: +thHdrH.toFixed(1),
                },
              };
            })()`);
            if (snap.issues.length) failures.push(`${w}/${dir}/${d}/${ts}: ${snap.issues.join('; ')}`);
            if (w === 443 && dir === 'ltr' && d === 1 && ts === 1) sample443 = snap.metrics;
          }
        }
      }

      // Trusted click isolation at 443x862 and 375x812 coarse (LTR & RTL).
      const clickAt = async (x: number, y: number) => {
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
        await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
        await waitFrames(cdp!, 1);
      };
      const clickFailures: string[] = [];
      for (const [w, h] of [[443, 862], [375, 812]] as const) {
        await setViewport(cdp!, w, h, true);
        for (const dir of ['ltr', 'rtl'] as const) {
          await cdp!.eval(`(() => {
            const html = document.documentElement;
            html.dir = ${JSON.stringify(dir)};
            html.style.removeProperty('--imp-density');
            html.style.removeProperty('--imp-text-scale');
            window.__chipStage.hits.length = 0;
          })()`);
          await waitFrames(cdp!, 2);
          const ptFor = async (v: string, kind: string) => cdp!.eval<{ x: number; y: number }>(`(async () => {
            const { feedSec, feedEl } = window.__chipStage;
            feedEl.scrollToItem(${JSON.stringify(v)}, { align: 'center' });
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const art = feedSec.querySelector('[data-v="' + ${JSON.stringify(v)} + '"]');
            if (${JSON.stringify(kind)} === 'prov-edge') {
              const pr = art.querySelector('.swarm-prov-pill').getBoundingClientRect();
              const cr = art.querySelector('.swarm-wait-clear').getBoundingClientRect();
              return { x: Math.min(pr.right - 2, Math.max(pr.left + 2, (cr.left + cr.right) / 2)), y: pr.bottom - 1 };
            }
            const sel = ${JSON.stringify(kind)};
            const r = art.querySelector(sel).getBoundingClientRect();
            return { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
          })()`);
          for (const [v, kind] of [
            ['full-pw', 'prov-edge'],
            ['compact-pw', 'prov-edge'],
            ['full-pw', '.swarm-wait-action'],
            ['full-pw', '.swarm-wait-clear'],
            ['full-pw-agent', '.swarm-wait-pill a.swarm-agent-ref'],
          ] as const) {
            const pt = await ptFor(v, kind);
            await clickAt(pt.x, pt.y);
          }
          const got = await cdp!.eval<string[]>('window.__chipStage.hits.slice()');
          const ok = got.length === 5
            && got[0] === 'prov:full-pw'
            && got[1] === 'prov:cpw'
            && got[2] === 'act:full-pw'
            && got[3] === 'clear:full-pw'
            && (got[4] === 'agent:worker-alpha' || got[4] === 'profile:worker-alpha');
          if (!ok) clickFailures.push(`${w}/${dir}: ${JSON.stringify(got)}`);
        }
      }

      // Capture 443x862 dark screenshot for visual inspection.
      await setViewport(cdp!, 443, 862, true);
      await cdp!.eval(`(() => {
        const html = document.documentElement;
        html.dir = 'ltr';
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';
        html.style.colorScheme = 'dark';
        window.__chipStage.feedEl.scrollerElement.scrollTop = 0;
      })()`);
      await waitFrames(cdp!, 3);
      await maybeShot(cdp!, 'chips-tight-443x862-dark');

      await cdp!.eval(`(() => {
        const s = window.__chipStage;
        if (s) { s.ac.abort(); s.host.remove(); delete window.__chipStage; }
        const html = document.documentElement;
        html.dir = 'ltr';
        html.dataset.theme = 'warm-paper';
        html.dataset.scheme = 'light';
        html.style.colorScheme = 'light';
        html.style.removeProperty('--imp-density');
        html.style.removeProperty('--imp-text-scale');
      })()`);
      await setViewport(cdp!, 1440, 900, false);

      t.diagnostic(`CHIPS_443=${JSON.stringify(sample443)}`);
      t.diagnostic(`CHIPS_SETUP=${JSON.stringify(setup)}`);
      assert.deepEqual(failures, [], `chip spacing/hit failures:\n${failures.join('\n')}`);
      assert.deepEqual(setup.pwOrder, ['swarm-entry-provenance', 'swarm-entry-waiting']);
      assert.deepEqual(setup.wpOrder, ['swarm-entry-provenance', 'swarm-entry-waiting']);
      assert.equal(setup.focusKept, true, 'focus stays on .swarm-wait-action when provenance hydrates');
      assert.deepEqual(clickFailures, [], `chip click isolation failures:\n${clickFailures.join('\n')}`);
      assert.deepEqual(errors.slice(errBefore), [], `page/console errors: ${JSON.stringify(errors.slice(errBefore))}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('[task-407] runs /btw as an isolated side-question thread across thread/task/channel/non-Chat, preserves draft/scroll/waits, handles bare/multiline/error/attachment/offline, and fits 1440/443/375', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}; errors=${JSON.stringify(errors)}`);
      };
      const pressEnter = async (): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
        await cdp!.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
        await waitFrames(cdp!, 3);
      };
      const setInput = async (val: string): Promise<void> => {
        await cdp!.eval(`(() => {
          const inp = window.__t6342.wb.omnibox.element.inputElement;
          inp.focus();
          inp.value = ${JSON.stringify(val)};
          inp.setSelectionRange(inp.value.length, inp.value.length);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        })()`);
        await waitFrames(cdp!, 3);
      };
      await setViewport(cdp!, 1440, 900, false);
      await cdp!.send('Page.navigate', { url: `${origin}/?strictEdges=1&btw=1` });
      await waitUntil(`Boolean(window.__t6342 && document.querySelector('.swarm-feed article[data-message-id="msg-many"]'))`, 'btw boot');
      const feedCount0 = await cdp!.eval<number>(`document.querySelectorAll('.swarm-feed article.swarm-entry').length`);

      // 1. Open msg-many (mid-turn), scroll mid-way, save unsent draft, check autocomplete & bare /btw.
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: 'msg-many' })`);
      await waitUntil(`Boolean(document.querySelector('.swarm-thread[data-open="true"] article.swarm-entry'))`, 'msg-many open');
      await waitFrames(cdp!, 4);
      const savedTop = await cdp!.eval<number>(`(() => {
        const sc = document.querySelector('.swarm-thread imp-feed').scrollerElement;
        sc.scrollTop = 600;
        sc.dispatchEvent(new Event('scroll'));
        return sc.scrollTop;
      })()`);
      assert.ok(savedTop > 100, `expected scrolled parent thread, got ${savedTop}`);
      await setInput('parent unsent draft');
      await setInput('/bt');
      assert.equal(await cdp!.eval<boolean>(`Boolean(document.querySelector('#workbench-omnibox [data-item-id="slash:btw"]'))`), true, '/btw in autocomplete');
      await setInput('/btw   ');
      await pressEnter();
      const bare = await cdp!.eval<{ hint: string; focused: boolean; calls: number; sent: number }>(`(() => {
        const h = document.querySelector('[data-widget="workbench.omnibox"] [data-part="command-hint"]');
        return { hint: h && !h.hidden ? h.textContent.trim() : '', focused: document.activeElement === window.__t6342.wb.omnibox.element.inputElement, calls: window.__btw.calls.length, sent: window.__t6342.sentArgs.length };
      })()`);
      assert.equal(bare.hint, 'Enter a question after /btw.');
      assert.equal(bare.focused, true);
      assert.equal(bare.calls, 0);
      assert.equal(bare.sent, 0);

      // 2. RPC error preserves /btw draft and never leaks literal /btw into parent thread.
      await cdp!.eval(`window.__btw.nextError = { status: 500, message: 'boom' }`);
      await setInput('/btw should stay on error');
      await pressEnter();
      await waitFrames(cdp!, 5);
      assert.equal(await cdp!.eval<string>(`window.__t6342.wb.omnibox.element.inputElement.value`), '/btw should stay on error');
      assert.equal(await cdp!.eval<number>(`window.__t6342.sentArgs.length`), 0);
      assert.equal(await cdp!.eval<string>(`window.__t6342.wb.params.peek().thread`), 'msg-many');

      // 3. Multiline /btw + deferred attachment opens isolated side-question pane (not in feed).
      await setInput('/btw why cache?\nline two');
      await cdp!.eval(`(() => {
        const dt = new DataTransfer();
        dt.items.add(new File(['hi'], 'note.txt', { type: 'text/plain' }));
        document.querySelector('.imp-wb-omnibox').dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }));
      })()`);
      await waitFrames(cdp!, 2);
      await pressEnter();
      assert.equal(await cdp!.eval<number>(`window.__btw.calls.length`), 0, 'waits for upload');
      await cdp!.eval(`window.__pendingUploads.shift()?.resolve({ blobId: 'a'.repeat(64), name: 'note.txt', mime: 'text/plain', size: 2 })`);
      await waitUntil(`window.__btw.calls.length === 1 && (window.__t6342.wb.params.peek().thread || '').startsWith('branch-')`, 'btw opened');
      await waitUntil(`document.querySelector('.swarm-thread-title')?.textContent === 'Side question'`, 'side title');
      const b1 = await cdp!.eval<string>(`window.__t6342.wb.params.peek().thread`);
      const call1 = await cdp!.eval<Record<string, unknown>>(`window.__btw.calls[0]`);
      assert.equal(call1['body'], 'why cache?\nline two');
      assert.equal(call1['thread_id'], 'msg-many');
      assert.equal(call1['source_view'], 'chat');
      assert.equal((call1['attachments'] as unknown[]).length, 1);
      assert.equal(await cdp!.eval<number>(`document.querySelectorAll('.swarm-feed article.swarm-entry').length`), feedCount0);
      const originTxt = await cdp!.eval<string>(`document.querySelector('.swarm-thread [data-part="origin-link"]')?.textContent?.trim() ?? ''`);
      assert.match(originTxt, /Started from/);
      assert.doesNotMatch(originTxt, /branch-|lead-f-/);

      // 4. Follow-up inside B stays isolated; active read-only fork shows @lead (0 leaked fork handles).
      await setInput('follow-up inside btw');
      await pressEnter();
      await waitUntil(`window.__t6342.sentArgs.some((a) => a.body === 'follow-up inside btw' && a.replyTo === ${JSON.stringify(b1)})`, 'follow-up sent');
      await cdp!.eval(`window.__t6342.baseTransport.commit({ storeId: 'default', clientOpId: 'btw-fk-on', preconditions: [], ops: [{ PutNode: { id: 'agent:lead-f-9', tags: ['actor', 'agent', 'ephemeral', 'role:lead', 'fork_of:lead'], body: { role: 'lead', meta: { liveness: 'online', fork_of: 'lead', fork_read_only: true, fork_origin_thread: ${JSON.stringify(b1)}, active_turn: true, active_phase: 'thinking', active_thread: ${JSON.stringify(b1)}, heartbeat_ms: Date.now() } } } }] })`);
      await waitFrames(cdp!, 4);
      assert.doesNotMatch(await cdp!.eval<string>(`document.querySelector('.swarm-thread')?.textContent ?? ''`), /lead-f-9|branch-/);

      // 5. Close restores parent msg-many, unsent draft, and scroll; reopen link opens B again.
      await cdp!.eval(`document.querySelector('.swarm-thread [data-action="close-thread"]').click()`);
      await waitUntil(`window.__t6342.wb.params.peek().thread === 'msg-many'`, 'returned to msg-many');
      await waitFrames(cdp!, 5);
      assert.equal(await cdp!.eval<string>(`window.__t6342.wb.omnibox.element.inputElement.value`), 'parent unsent draft');
      const restoredTop = await cdp!.eval<number>(`document.querySelector('.swarm-thread imp-feed').scrollerElement.scrollTop`);
      assert.ok(Math.abs(restoredTop - savedTop) < 120, `scroll not restored: ${restoredTop} vs ${savedTop}`);
      await waitUntil(`Boolean(document.querySelector('.swarm-thread [data-part="side-questions"]:not([hidden])'))`, 'reopen link visible');
      await cdp!.eval(`document.querySelector('.swarm-thread [data-part="side-questions"]').click()`);
      await waitUntil(`window.__t6342.wb.params.peek().thread === ${JSON.stringify(b1)}`, 'reopened b1');

      // 6. Viewport geometry (1440x900, 443x862, 375x812): 0px overflow, density & >=44x44 coarse hit box.
      for (const [w, h, coarse] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
        await setViewport(cdp!, w, h, coarse);
        await waitFrames(cdp!, 3);
        const g = await cdp!.eval<{ ov: number; barH: number; hitW: number; hitH: number }>(`(() => {
          const el = document.querySelector('.swarm-thread [data-part="origin-link"]');
          const bar = document.querySelector('.swarm-thread [data-part="thread-provenance"]');
          const r = el.getBoundingClientRect();
          const ps = getComputedStyle(el, '::before');
          const pw = ps.content && ps.content !== 'none' ? parseFloat(ps.width) || 0 : 0;
          const ph = ps.content && ps.content !== 'none' ? parseFloat(ps.height) || 0 : 0;
          return { ov: document.documentElement.scrollWidth - window.innerWidth, barH: bar.getBoundingClientRect().height, hitW: Math.max(r.width, pw), hitH: Math.max(r.height, ph) };
        })()`);
        assert.ok(g.ov <= 0, `${w}x${h} overflow=${g.ov}`);
        assert.ok(g.barH <= (coarse ? 56 : 40), `${w}x${h} barH=${g.barH}`);
        if (coarse) assert.ok(g.hitW >= 44 && g.hitH >= 44, `${w}x${h} hit=${g.hitW}x${g.hitH}`);
      }
      await setViewport(cdp!, 1440, 900, false);

      // 7. Waiting parent stays waiting; open task (?task=task-42), channel root, non-Chat + offline replay, and leading-space literal.
      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: 'msg-wait' })`);
      await waitFrames(cdp!, 3);
      await setInput('/btw check wait');
      await pressEnter();
      await waitUntil(`window.__btw.calls.length === 2`, 'wait btw');
      assert.equal(await cdp!.eval<boolean>(`window.__t6342.memState.node('msg-wait').peek().tags.includes('waiting:human:jdoe')`), true);

      await cdp!.eval(`window.__t6342.wb.navigateView('tasks', { task: 'task-42' })`);
      await waitFrames(cdp!, 3);
      await setInput('/btw task aside');
      await pressEnter();
      await waitUntil(`window.__btw.calls.length === 3 && window.__t6342.wb.params.peek().view === 'chat'`, 'task btw');
      assert.equal(await cdp!.eval<string>(`window.__btw.calls[2].node_id`), 'task-42');
      assert.equal(await cdp!.eval<string>(`window.__btw.calls[2].source_view`), 'tasks');
      await cdp!.eval(`document.querySelector('.swarm-thread [data-action="close-thread"]').click()`);
      await waitUntil(`window.__t6342.wb.params.peek().view === 'tasks' && window.__t6342.wb.params.peek().task === 'task-42'`, 'returned to task-42');

      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: 'ops', thread: '' })`);
      await waitFrames(cdp!, 3);
      await setInput('/btw ops root aside');
      await pressEnter();
      await waitUntil(`window.__btw.calls.length === 4`, 'ops root btw');
      assert.equal(await cdp!.eval<string>(`window.__btw.calls[3].channel`), 'ops');
      assert.equal(await cdp!.eval<unknown>(`window.__btw.calls[3].thread_id ?? null`), null);

      await cdp!.eval(`window.__t6342.wb.navigateView('flywheel')`);
      await waitFrames(cdp!, 3);
      await cdp!.eval(`window.__btw.offline = true; window.__t6342.baseTransport.setFaults({ offline: true });`);
      await waitFrames(cdp!, 2);
      await setInput('/btw offline aside');
      await pressEnter();
      await waitUntil(`window.__t6342.memState.outbox.peek().some((e) => e.action?.kind === 'swarm.btw.send' && e.status !== 'acked')`, 'btw queued offline');
      assert.equal(await cdp!.eval<number>(`window.__btw.calls.length`), 4);
      await cdp!.eval(`window.__btw.offline = false; window.__t6342.baseTransport.clearFaults();`);
      await waitUntil(`window.__btw.calls.length === 5 && window.__t6342.memState.outbox.peek().every((e) => e.status === 'acked')`, 'btw drained');
      assert.equal(await cdp!.eval<string>(`window.__btw.calls[4].source_view`), 'flywheel');
      assert.equal(await cdp!.eval<string>(`window.__btw.calls[4].channel`), 'main');

      await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', channel: '', thread: '' })`);
      await waitFrames(cdp!, 3);
      assert.equal(await cdp!.eval<number>(`document.querySelectorAll('.swarm-feed article.swarm-entry').length`), feedCount0);
      await setInput(' /btw literal text');
      await pressEnter();
      await waitUntil(`window.__t6342.sentArgs.some((a) => a.body === '/btw literal text')`, 'literal sent');

      assert.deepEqual(await cdp!.eval<string[]>('window.__t6342.widgetErrors'), []);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });

    it('task-470: confines Select All strictly to a single message across Chat, Thread, and split Chat+Thread (1440x900, 443x862, 375x812, LTR & RTL)', async () => {
      errors.length = 0;
      const waitUntil = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          if (await cdp!.eval<boolean>(expr).catch(() => false)) return;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error(`timed out waiting for ${label}`);
      };
      const waitMounted = () => waitUntil(
        `Boolean(window.__t6342 && document.querySelector('#pane-chat [data-message-id="msg-many"] .swarm-reply-bar'))`,
        'task-470 workbench feed mount',
      );
      const runHardwareCtrlA = async (): Promise<void> => {
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'rawKeyDown',
          key: 'a',
          code: 'KeyA',
          modifiers: 2, // Ctrl on Linux
          windowsVirtualKeyCode: 65,
          nativeVirtualKeyCode: 65,
          commands: ['selectAll'],
        });
        await cdp!.send('Input.dispatchKeyEvent', {
          type: 'keyUp',
          key: 'a',
          code: 'KeyA',
          modifiers: 2,
          windowsVirtualKeyCode: 65,
          nativeVirtualKeyCode: 65,
        });
        await waitFrames(cdp!, 2);
      };

      const assertSingleMsgSelection = (got: string, wantSubstr: string, forbidden: RegExp, label: string): void => {
        assert.ok(got.includes(wantSubstr), `${label}: expected "${wantSubstr}" in ${JSON.stringify(got)}`);
        assert.doesNotMatch(got, forbidden, `${label}: leaked cross-message/chrome text: ${JSON.stringify(got)}`);
      };

      // Navigate to live Workbench Chat + Thread harness and seed rich/system/first/middle/last/sole messages.
      await setViewport(cdp!, 1440, 900, false);
      await cdp!.send('Page.navigate', { url: `${origin}/` });
      await waitMounted();
      await cdp!.eval(`(async () => {
        const { transport, pageAc } = window.__t6342;
        const t0 = Date.UTC(2026, 11, 20, 6, 0, 0);
        const fence = String.fromCharCode(96, 96, 96);
        await transport.commit({
          storeId: 'default',
          clientOpId: 't470-seed',
          preconditions: [],
          ops: [
            { PutNode: { id: 'msg-t470-code', tags: ['message'], body: { author: 'agent:worker1', text: 'Check code:\\n\\n' + fence + 'ts\\nexport const ok = 1;\\n' + fence, seq: 901, created_at: t0 } } },
            { PutNode: { id: 'msg-t470-audit', tags: ['message', 'audit'], body: { author: 'system', kind: 'audit', text: 'System notice alpha', seq: 902, created_at: t0 + 1000 } } },
            { PutNode: { id: 'msg-t470-tail', tags: ['message'], body: { author: 'alex', text: 'Final tail message body', seq: 903, created_at: t0 + 2000 } } },
            { PutNode: { id: 'msg-t470-solo-root', tags: ['message'], body: { author: 'jdoe', text: 'Sole thread root only', seq: 904, created_at: t0 + 3000 } } },
          ],
        }, pageAc.signal);
      })()`);
      await waitUntil(
        `Boolean(document.querySelector('#pane-chat [data-message-id="msg-t470-tail"]') && document.querySelector('#pane-chat [data-message-id="msg-t470-code"] imp-code-block [data-part="line"]'))`,
        't470 seeded rows mounted',
      );

      for (const dir of ['ltr', 'rtl'] as const) {
        await cdp!.eval(`document.documentElement.dir = ${JSON.stringify(dir)};`);
        await waitFrames(cdp!, 3);

        // --- A. Desktop 1440x900 split Chat + Thread ---
        await setViewport(cdp!, 1440, 900, false);
        // Open msg-one thread so desktop split Chat + Thread are both visible simultaneously.
        await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: 'msg-one' })`);
        await waitUntil(
          `Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] [data-message-id="msg-one"]') && document.querySelector('#pane-chat-detail [data-message-id="reply-1-of-one"]'))`,
          `split Chat+Thread ready (${dir})`,
        );
        await waitFrames(cdp!, 3);

        // A1. Caret & partial selection in first Chat message -> single & repeated Ctrl+A + native execCommand('selectAll').
        await cdp!.eval(`(() => {
          const feed = document.querySelector('#pane-chat imp-feed');
          feed.scrollToItem('msg-long-zero', { align: 'start' });
        })()`);
        await waitUntil(`Boolean(document.querySelector('#pane-chat [data-message-id="msg-long-zero"] imp-markdown p'))`, `first chat msg visible (${dir})`);
        await cdp!.eval(`(() => {
          document.activeElement?.blur?.();
          const p = document.querySelector('#pane-chat [data-message-id="msg-long-zero"] imp-markdown p');
          const sel = window.getSelection();
          sel.collapse(p.firstChild, 2);
        })()`);
        await runHardwareCtrlA();
        const firstCtrlA = await cdp!.eval<string>(`window.getSelection().toString()`);
        assertSingleMsgSelection(firstCtrlA, 'detailed status update.', /Follow-up note|Final tail message|Thread|1 reply|Testing\?|alex/i, `${dir} desktop first Ctrl+A`);
        await runHardwareCtrlA();
        assert.equal(await cdp!.eval<string>(`window.getSelection().toString()`), firstCtrlA, `${dir} desktop repeated Ctrl+A stays confined`);

        await cdp!.eval(`(() => {
          const p = document.querySelector('#pane-chat [data-message-id="msg-long-zero"] imp-markdown p');
          window.getSelection().setBaseAndExtent(p.firstChild, 0, p.firstChild, 6);
          document.execCommand('selectAll');
        })()`);
        await waitFrames(cdp!, 2);
        assertSingleMsgSelection(
          await cdp!.eval<string>(`window.getSelection().toString()`),
          'detailed status update.',
          /Follow-up note|Final tail message|Thread|1 reply|Testing\?|alex/i,
          `${dir} desktop first native selectAll`,
        );

        // A2. Compact row gutter click -> Ctrl+A & native selectAll confine strictly to compact body.
        await cdp!.eval(`(() => {
          const row = document.querySelector('#pane-chat [data-message-id="msg-compact-one"]');
          const gutter = row.querySelector('.swarm-compact-time');
          gutter.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 4, clientY: 4 }));
          window.getSelection().removeAllRanges();
          gutter.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 4, clientY: 4 }));
          document.activeElement?.blur?.();
        })()`);
        await runHardwareCtrlA();
        assert.equal(
          await cdp!.eval<string>(`window.getSelection().toString().trim()`),
          'Follow-up note in the same 5-minute window.',
          `${dir} desktop compact gutter Ctrl+A`,
        );

        // A3. Message header click on rich code-block message -> Ctrl+A selects strictly that message body (no Copy / author / siblings).
        await cdp!.eval(`(() => {
          document.querySelector('#pane-chat imp-feed').jumpToLatest();
        })()`);
        await waitUntil(`Boolean(document.querySelector('#pane-chat [data-message-id="msg-t470-code"] .imp-message-header'))`, `code row visible (${dir})`);
        await cdp!.eval(`(() => {
          const head = document.querySelector('#pane-chat [data-message-id="msg-t470-code"] .imp-message-header');
          head.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 6, clientY: 6 }));
          window.getSelection().removeAllRanges();
          head.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 6, clientY: 6 }));
          document.activeElement?.blur?.();
        })()`);
        await runHardwareCtrlA();
        const codeSel = await cdp!.eval<string>(`window.getSelection().toString()`);
        assertSingleMsgSelection(codeSel, 'export const ok = 1;', /Final tail message|System notice alpha|worker1|Copy|Thread/i, `${dir} desktop code-block message header Ctrl+A`);

        // A4. System/audit row -> Ctrl+A selects strictly the audit text (not timestamp or sibling messages).
        await cdp!.eval(`(() => {
          const row = document.querySelector('#pane-chat [data-message-id="msg-t470-audit"]');
          row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 8, clientY: 8 }));
          window.getSelection().removeAllRanges();
          row.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 8, clientY: 8 }));
          document.activeElement?.blur?.();
        })()`);
        await runHardwareCtrlA();
        assert.equal(
          await cdp!.eval<string>(`window.getSelection().toString().trim()`),
          'System notice alpha',
          `${dir} desktop audit row Ctrl+A`,
        );

        // A5. Split-pane Thread: native selectAll on thread root (first) and last reply (last) + right-click contextmenu + container focusin.
        await cdp!.eval(`(() => {
          const rootTxt = document.querySelector('#pane-chat-detail [data-message-id="msg-one"] imp-markdown p').firstChild;
          const sel = window.getSelection();
          sel.setBaseAndExtent(rootTxt, 0, rootTxt, 4);
          document.execCommand('selectAll');
        })()`);
        await waitFrames(cdp!, 2);
        assert.equal(
          await cdp!.eval<string>(`window.getSelection().toString().trim()`),
          'Testing?',
          `${dir} desktop split Thread root native selectAll`,
        );

        await cdp!.eval(`(() => {
          const th = document.querySelector('#pane-chat-detail .swarm-thread');
          const rTxt = document.querySelector('#pane-chat-detail [data-message-id="reply-1-of-one"] imp-markdown p').firstChild;
          rTxt.parentElement.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 2, clientX: 12, clientY: 12 }));
          window.getSelection().setBaseAndExtent(rTxt, 0, rTxt, 3);
          rTxt.parentElement.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
          th.focus();
          document.execCommand('selectAll');
        })()`);
        await waitFrames(cdp!, 2);
        const replyNativeSel = await cdp!.eval<string>(`window.getSelection().toString().trim()`);
        assert.equal(replyNativeSel, 'First reply on msg-one', `${dir} desktop split Thread last reply native selectAll`);

        // A6. Escape clears active message selection WITHOUT closing the open split Thread on first press!
        await sendKey(cdp!, 'Escape', 'Escape', 27);
        await waitFrames(cdp!, 2);
        assert.equal(await cdp!.eval<string>(`window.getSelection().toString()`), '', `${dir} Escape clears message selection`);
        assert.equal(await cdp!.eval<string>(`window.__t6342.wb.params.peek().thread`), 'msg-one', `${dir} first Escape must only clear selection, keeping Thread open`);

        // A7. Switching to sole-message Thread & focusing pane/feed/body:
        //     (i) pane/feed/body focus with no targeted message suppresses whole-page Ctrl+A and native selectAll.
        //     (ii) sole message body selection + native selectAll confines strictly to sole message body.
        await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: 'msg-t470-solo-root' })`);
        await waitUntil(`Boolean(document.querySelector('#pane-chat-detail [data-message-id="msg-t470-solo-root"] imp-markdown p'))`, `sole thread ready (${dir})`);
        await cdp!.eval(`(() => {
          const sec = document.querySelector('#pane-chat .swarm-feed');
          sec.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 2, clientY: 2 }));
          window.getSelection().removeAllRanges();
          sec.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'mouse', button: 0, clientX: 2, clientY: 2 }));
          document.querySelector('#pane-chat-detail .swarm-thread').focus();
        })()`);
        await runHardwareCtrlA();
        assert.equal(await cdp!.eval<string>(`window.getSelection().toString()`), '', `${dir} Ctrl+A with empty thread pane focused must select nothing`);
        await cdp!.eval(`document.activeElement?.blur?.(); document.body.focus();`);
        await runHardwareCtrlA();
        assert.equal(await cdp!.eval<string>(`window.getSelection().toString()`), '', `${dir} Ctrl+A with document.body focused must select nothing`);

        await cdp!.eval(`(() => {
          const p = document.querySelector('#pane-chat-detail [data-message-id="msg-t470-solo-root"] imp-markdown p');
          window.getSelection().collapse(p.firstChild, 2);
          document.execCommand('selectAll');
        })()`);
        await waitFrames(cdp!, 2);
        assert.equal(
          await cdp!.eval<string>(`window.getSelection().toString().trim()`),
          'Sole thread root only',
          `${dir} sole message native selectAll`,
        );

        // A8. Omnibox & FilterBox Select All remain 100% native.
        await cdp!.eval(`(() => {
          const inp = window.__t6342.wb.omnibox.element.inputElement;
          window.__t6342.wb.omnibox.element.value = 'My omnibox draft';
          inp.focus();
        })()`);
        await runHardwareCtrlA();
        assert.equal(await cdp!.eval<string>(`window.getSelection().toString().trim()`), 'My omnibox draft', `${dir} omnibox Ctrl+A untouched`);
        await cdp!.eval(`window.__t6342.wb.omnibox.element.value = ''; window.__t6342.wb.omnibox.element.inputElement.blur();`);

        await cdp!.eval(`(async () => {
          const bar = document.querySelector('#pane-chat .swarm-feed-bar');
          const fb = document.querySelector('#pane-chat imp-filter-box');
          if (bar) { bar.dataset.t470WasHidden = String(bar.hidden); bar.hidden = false; }
          if (fb) {
            fb.dataset.t470WasHidden = String(fb.hidden);
            fb.hidden = false;
            fb.open = true;
            fb.value = 'alpha filter';
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            fb.inputElement.focus();
            fb.inputElement.setSelectionRange(0, 0);
          }
        })()`);
        await runHardwareCtrlA();
        const fbSel = await cdp!.eval<string>(`(() => {
          const fb = document.querySelector('#pane-chat imp-filter-box');
          const inp = fb?.inputElement;
          return inp ? inp.value.slice(inp.selectionStart, inp.selectionEnd) : '';
        })()`);
        assert.equal(fbSel, 'alpha filter', `${dir} filter-box Ctrl+A untouched`);
        await cdp!.eval(`(() => {
          const bar = document.querySelector('#pane-chat .swarm-feed-bar');
          const fb = document.querySelector('#pane-chat imp-filter-box');
          if (fb) {
            fb.value = '';
            fb.open = false;
            if (fb.dataset.t470WasHidden === 'true') { fb.hidden = true; delete fb.dataset.t470WasHidden; }
            fb.inputElement?.blur();
          }
          if (bar && bar.dataset.t470WasHidden === 'true') { bar.hidden = true; delete bar.dataset.t470WasHidden; }
        })()`);

        // --- B. Mobile coarse touch viewports (443x862 & 375x812) ---
        for (const [mw, mh] of [[443, 862], [375, 812]] as const) {
          await setViewport(cdp!, mw, mh, true);
          await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: '' })`);
          await waitUntil(`Boolean(document.querySelector('#pane-chat [data-message-id="msg-t470-tail"] imp-markdown p'))`, `mobile ${mw}x${mh} chat ready (${dir})`);
          // Simulate mobile touch long-press word selection -> OS touch-callout Select All on last message in Chat.
          await cdp!.eval(`(() => {
            const p = document.querySelector('#pane-chat [data-message-id="msg-t470-tail"] imp-markdown p');
            p.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 40, clientY: 40 }));
            window.getSelection().setBaseAndExtent(p.firstChild, 0, p.firstChild, 5);
            p.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 40, clientY: 40 }));
            document.execCommand('selectAll');
          })()`);
          await waitFrames(cdp!, 2);
          assert.equal(
            await cdp!.eval<string>(`window.getSelection().toString().trim()`),
            'Final tail message body',
            `${dir} mobile ${mw}x${mh} last-message touch-callout selectAll`,
          );

          // Tap outside clears selection on mobile.
          await cdp!.eval(`(() => {
            const top = document.querySelector('#pane-topbar');
            top.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 10, clientY: 10 }));
            top.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 10, clientY: 10 }));
          })()`);
          await waitFrames(cdp!, 2);
          assert.equal(await cdp!.eval<string>(`window.getSelection().toString()`), '', `${dir} mobile ${mw}x${mh} tap outside clears selection`);

          // Mobile Thread view: sole/first message touch-callout selectAll stays strictly bounded.
          await cdp!.eval(`window.__t6342.wb.setParams({ view: 'chat', thread: 'msg-one' })`);
          await waitUntil(`Boolean(document.querySelector('#pane-chat-detail .swarm-thread[data-open="true"] [data-message-id="msg-one"] imp-markdown p'))`, `mobile ${mw}x${mh} thread ready (${dir})`);
          await cdp!.eval(`(() => {
            const p = document.querySelector('#pane-chat-detail [data-message-id="msg-one"] imp-markdown p');
            p.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 30, clientY: 30 }));
            window.getSelection().setBaseAndExtent(p.firstChild, 0, p.firstChild, 4);
            p.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerType: 'touch', isPrimary: true, button: 0, clientX: 30, clientY: 30 }));
            document.execCommand('selectAll');
          })()`);
          await waitFrames(cdp!, 2);
          assert.equal(
            await cdp!.eval<string>(`window.getSelection().toString().trim()`),
            'Testing?',
            `${dir} mobile ${mw}x${mh} Thread touch-callout selectAll`,
          );
        }
      }

      await cdp!.eval(`document.documentElement.dir = 'ltr';`);
      await setViewport(cdp!, 1440, 900, false);
      assert.deepEqual(await cdp!.eval<string[]>('window.__t6342.widgetErrors'), []);
      assert.deepEqual(errors, [], `page/console errors: ${JSON.stringify(errors)}`);
      await cdp!.send('Page.navigate', { url: 'about:blank' });
    });
  },
);
