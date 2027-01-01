/**
 * Deterministic headless Chrome CDP regression suite for Pillar 4 wire diet (task-6989):
 * - Boot (real mountWorkbench + liveSync + compiled swarm plugin): exactly 1 actor/agent
 *   POST /api/read sub-read (0 duplicate tags vs any_tags), heavy body.spec fields projected out,
 *   and non-actor nodes tagged `agent` (e.g. task-459) excluded from shell agent mentions.
 * - Agents mount: 0 POST /api/read TableQuery('models') calls (even with a 3.2 MB models table),
 *   bounded task/plugin queries, lazy bounded message/goal queries, total Agents API wire < 150 KB gz.
 * - Live SSE `domain_rev` bump on `models` refreshes /api/models/catalog with 0 TableQuery('models').
 * - Opening Edit on an agent lazily fetches GET /api/agents/{id} and populates omitted spec.description.
 *
 * Fail-closed when `IMP_REQUIRE_CDP=1`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readdirSync, readFileSync} from 'node:fs';
import {createServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import type {AddressInfo} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';
import {gzipSync} from 'node:zlib';

import {findChromeBin, resolveTmpParent, stopChromeAndCleanProfile} from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_DIR = resolve(TEST_DIR, '../../../..');
const ENV_ASSETS_ROOT = process.env['IMP_UI_ASSETS_ROOT']
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'])
  : '';
const ASSETS_ROOT = ENV_ASSETS_ROOT && existsSync(join(ENV_ASSETS_ROOT, 'clients', 'web', 'dist', 'asset_manifest.json'))
  ? ENV_ASSETS_ROOT
  : REPO_DIR;
const UI_DIR = join(ASSETS_ROOT, 'clients', 'web');
const SWARM_DIST = join(ASSETS_ROOT, 'packages', 'swarm', 'ui', 'dist');
const WB_UI = join(ASSETS_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST = join(WB_UI, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN = findChromeBin();
const SKIP_CDP = !CHROME_BIN && !REQUIRE_CDP
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const HASH = MANIFEST.asset_manifest_hash;
const PSHA = '0123456789abcdef';
const STORE_UID = 'uid_wirediet6989';
const SCHEMA_VERSION = 8;
const VIEWER_SCOPE = '0123456789abcdef';
const EXPECTED_ACTOR_OMIT = [
  'spec.allowed_peers', 'spec.description', 'spec.env', 'spec.meta',
  'spec.prompt', 'spec.skills', 'spec.system_prompt', 'spec.tools',
];
const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function makeNoise(seed: number, len: number): string {
  let x = seed >>> 0 || 1;
  const chunks: string[] = [];
  let n = 0;
  while (n < len) {
    x ^= x << 13;
    x ^= x >>> 17;
    x ^= x << 5;
    const s = (x >>> 0).toString(36).padStart(6, '0');
    chunks.push(s);
    n += s.length;
  }
  return chunks.join('').slice(0, len);
}

interface SeedNode {
  id: string;
  tags: string[];
  owner: string;
  version: number;
  updated_at: number;
  body: Record<string, unknown>;
}

function omitPath(body: Record<string, unknown>, path: string): void {
  const segs = path.split('.');
  let cur: unknown = body;
  for (let i = 0; i < segs.length - 1; i++) {
    if (!cur || typeof cur !== 'object' || Array.isArray(cur)) return;
    cur = (cur as Record<string, unknown>)[segs[i]!];
  }
  if (cur && typeof cur === 'object' && !Array.isArray(cur)) {
    delete (cur as Record<string, unknown>)[segs[segs.length - 1]!];
  }
}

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
    const s = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, s)}/dist/${rel.slice(s + 1)}`);
    if (alt.startsWith(`${UI_DIR}/`) && existsSync(alt)) return alt;
  }
  return null;
}

function buildImportMap(origin: string): string {
  const base = `${origin}/assets/${HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if ((k.startsWith('ui/core/') || k.startsWith('ui/components/')) && k.endsWith('.js')) {
      const grp = k.startsWith('ui/core/') ? 'core' : 'components';
      const rel = k.slice(`ui/${grp}/`.length);
      const url = `${base}/${grp}/${rel}`;
      imports[`@imp/${grp}/${rel}`] = url;
      imports[`@imp/${grp}/${rel.slice(0, -3)}`] = url;
    }
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

function flattenReads(body: Record<string, unknown>): Array<Record<string, unknown>> {
  const snap = body['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined;
  return Array.isArray(snap?.reads) ? snap.reads : [body];
}

function isActorRead(r: Record<string, unknown>): boolean {
  const n = r['Nodes'] as { tags?: string[]; any_tags?: string[] } | undefined;
  if (!n) return false;
  const has = (xs?: string[]) => Array.isArray(xs) && (xs.includes('actor') || xs.includes('agent'));
  return has(n.tags) || has(n.any_tags);
}

interface ApiLog {
  method: string;
  url: string;
  status: number;
  rawBytes: number;
  gzBytes: number;
  reqBody?: Record<string, unknown>;
  respText?: string;
}

describe('task-6989 wire diet CDP', { skip: SKIP_CDP }, () => {
  let server: Server;
  let origin = '';
  let chrome: ChildProcess;
  let profileDir = '';
  let cdp: {
    send: (m: string, p?: Record<string, unknown>) => Promise<Record<string, unknown>>;
    ev: <T>(expr: string) => Promise<T>;
    errors: string[];
    close: () => void;
  };

  const apiLogs: ApiLog[] = [];
  const sseClients = new Set<ServerResponse>();
  const patches: Array<{ id: string; body: Record<string, unknown> }> = [];
  let headSeq = 100;
  let modelsRev = 1;
  let catalogModels = [
    { id: 'model-alpha', label: 'Model Alpha', source_plugin: 'models', provider: 'local' },
    { id: 'model-beta', label: 'Model Beta', source_plugin: 'models', provider: 'local' },
  ];
  let agentGetCalls = 0;
  let agentListCalls = 0;
  let nodesOverride: SeedNode[] | null = null;
  let denyPoolStop = false;
  let poolStopReads = 0;
  let stallSse = false;
  let agentsListOverride: Array<Record<string, unknown>> | null = null;

  const now = Date.now();
  const nodes: SeedNode[] = [];
  for (let i = 0; i < 23; i++) {
    const shortId = i === 0 ? 'lead' : `worker-${i}`;
    const role = i === 0 ? 'lead' : 'worker';
    nodes.push({
      id: `agent:${shortId}`,
      tags: ['actor', 'agent', `role:${role}`, 'standing'],
      owner: 'human:owner',
      version: 1,
      updated_at: now - i * 1000,
      body: {
        spec: {
          role,
          model: i === 0 ? 'model-alpha' : 'model-beta',
          keep_alive: true,
          cwd: `/work/${shortId}`,
          target: `local://${shortId}`,
          display_name: i === 0 ? 'Lead Agent' : `Worker ${i}`,
          description: i === 0 ? 'FULL_LEAD_SPEC_DESCRIPTION' : `Desc for ${shortId}`,
          prompt: `PROMPT_SENTINEL_${shortId}_${makeNoise(1000 + i, 9000)}`,
          system_prompt: `SYSPROMPT_SENTINEL_${makeNoise(2000 + i, 500)}`,
        },
        meta: { status: i === 0 ? 'working' : 'idle', heartbeat_ms: now - 500 },
      },
    });
  }
  // Non-actor task tagged `agent` (must not become a shell agent mention).
  nodes.push({
    id: 'task-459',
    tags: ['task', 'agent', 'status:blocked'],
    owner: 'agent:lead',
    version: 1,
    updated_at: now - 500,
    body: { title: 'Agent topology task', status: 'blocked', description: makeNoise(99, 3000) },
  });
  for (let i = 0; i < 100; i++) {
    nodes.push({
      id: `msg-${i}`,
      tags: ['message', 'channel:main'],
      owner: 'agent:lead',
      version: 1,
      updated_at: now - (i + 1) * 2000,
      body: { author: 'lead', channel: 'main', body: makeNoise(3000 + i, 3500) },
    });
    nodes.push({
      id: `task-${i}`,
      tags: [i % 4 === 0 ? 'review' : 'task', 'status:in_progress'],
      owner: 'agent:lead',
      version: 1,
      updated_at: now - (i + 1) * 1500,
      body: {
        title: `Task ${i}`,
        status: 'in_progress',
        owner: 'agent:lead',
        description: makeNoise(4000 + i, 3000),
        acceptance: [makeNoise(5000 + i, 2000)],
        file_scopes: [makeNoise(6000 + i, 400)],
      },
    });
    nodes.push({
      id: `goal-${i}`,
      tags: ['goal'],
      owner: 'agent:lead',
      version: 1,
      updated_at: now - (i + 1) * 3000,
      body: { title: `Goal ${i}`, summary: makeNoise(7000 + i, 500) },
    });
  }
  const pluginRows = Array.from({ length: 38 }, (_, i) => ({
    columns: { id: { Text: `plugin-${i}` }, enabled: { Bool: true } },
    version: 1,
  }));
  // ~3.2 MB raw, high-entropy models table (would blow past 150 KB gz if ever queried).
  const modelRows = Array.from({ length: 64 }, (_, i) => ({
    columns: {
      id: { Text: `model-${i}` },
      status: { Text: 'ready' },
      meta: { Text: makeNoise(8000 + i, 50_000) },
    },
    version: 1,
  }));

  const evalRead = (r: Record<string, unknown>): Record<string, unknown> => {
    const active = nodesOverride ?? nodes;
    if (r['Nodes'] && typeof r['Nodes'] === 'object') {
      const q = r['Nodes'] as {
        tags?: string[]; any_tags?: string[]; exclude_tags?: string[];
        order_by?: string; limit?: number; omit_body?: string[];
      };
      let out = active.filter((n) =>
        (!q.tags?.length || q.tags.every((t) => n.tags.includes(t)))
        && (!q.any_tags?.length || q.any_tags.some((t) => n.tags.includes(t)))
        && (!q.exclude_tags?.length || q.exclude_tags.every((t) => !n.tags.includes(t))),
      );
      if (q.order_by === 'updated_at_desc') out = [...out].sort((a, b) => b.updated_at - a.updated_at);
      const lim = typeof q.limit === 'number' ? Math.min(500, Math.max(1, q.limit)) : 100;
      out = out.slice(0, lim);
      if (q.omit_body?.length) {
        out = out.map((n) => {
          const body = structuredClone(n.body);
          for (const p of q.omit_body!) omitPath(body, p);
          return { ...n, body };
        });
      }
      return { Nodes: out };
    }
    if (r['Node'] && typeof r['Node'] === 'object') {
      const id = (r['Node'] as { id?: string }).id;
      return { Node: active.find((n) => n.id === id) ?? null };
    }
    if (r['TableQuery'] && typeof r['TableQuery'] === 'object') {
      const tq = r['TableQuery'] as { table?: string; query?: { limit?: number } };
      const rows = tq.table === 'models' ? modelRows : tq.table === 'plugins' ? pluginRows : [];
      const lim = tq.query?.limit;
      return { TableRows: typeof lim === 'number' ? rows.slice(0, lim) : rows };
    }
    if (r['Edges']) return { Edges: [] };
    return { SyncMeta: { store_uid: STORE_UID, schema_version: SCHEMA_VERSION, head_seq: headSeq, events_floor_seq: 0 } };
  };

  const sendSse = (event: string, data: unknown): void => {
    const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
    for (const res of sseClients) res.write(frame);
  };

  const sendApiJson = (
    req: IncomingMessage,
    res: ServerResponse,
    url: string,
    payload: unknown,
    extraHeaders: Record<string, string> = {},
    reqBody?: Record<string, unknown>,
    keepText = false,
  ): void => {
    const text = JSON.stringify(payload);
    const raw = Buffer.from(text, 'utf8');
    const gz = gzipSync(raw);
    apiLogs.push({
      method: req.method ?? 'GET',
      url,
      status: 200,
      rawBytes: raw.length,
      gzBytes: gz.length,
      ...(reqBody ? { reqBody } : {}),
      ...(keepText ? { respText: text } : {}),
    });
    res.writeHead(200, {
      'content-type': MIME['.json']!,
      'content-encoding': 'gzip',
      'content-length': String(gz.length),
      ...extraHeaders,
    });
    res.end(gz);
  };

  before(async () => {
    if (!CHROME_BIN) throw new Error('IMP_REQUIRE_CDP=1 but Chrome binary not found');
    const swarmCss = readdirSync(SWARM_DIST).filter((f) => f.endsWith('.css')).sort();
    const manifest = {
      asset_manifest_hash: HASH,
      user_name: 'tester',
      disabled: [],
      attachmentSources: [],
      enabled: [
        {
          name: 'workbench', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${PSHA}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${PSHA}/ui/dist/index.js`,
          assetUrls: [],
          omnibox: { enabled: true },
          pages: [],
        },
        {
          name: 'swarm', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/swarm/${PSHA}/ui/dist/index.js`,
          assetUrls: [
            `/plugin-assets/swarm/${PSHA}/ui/dist/index.js`,
            ...swarmCss.map((c) => `/plugin-assets/swarm/${PSHA}/ui/dist/${c}`),
          ],
          omnibox: { enabled: true },
          pages: [
            {
              id: 'chat', plugin: 'swarm', title: 'Chat', description: 'Chat',
              icon: 'message-circle', ariaLabel: 'Chat', nav: 'primary', navOrder: 20, defaultPriority: 10,
              mode: 'module', layout: 'pane', widget: 'swarm.feed', omnibox: true, focus: true,
            },
            {
              id: 'agents', plugin: 'swarm', title: 'Agents', description: 'Agents',
              icon: 'cat', ariaLabel: 'Agents', nav: 'primary', navOrder: 40, defaultPriority: 40,
              navWidget: 'swarm.agents_pet',
              mode: 'module', layout: 'pane', widget: 'swarm.agents',
              params: ['agent', 'human', 'focus', 'status', 'q'],
              omnibox: true, focus: true,
            },
          ],
        },
      ],
    };

    server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/') {
        const uiBase = `${origin}/assets/${HASH}/ui`;
        const compCss = Object.keys(MANIFEST.assets)
          .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
          .sort()
          .map((k) => `<link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
          .join('');
        const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
          .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${PSHA}/ui/${c}">`)
          .join('');
        const instId = (u.searchParams.get('inst') ?? 'wire-diet-cdp').replace(/[^a-zA-Z0-9_-]/g, '');
        const html = `<!doctype html><html lang="en" data-theme="warm-paper" data-scheme="light"><head>
          <meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
          <meta name="imp-instance-id" content="${instId}">
          <meta name="imp-user-name" content="tester">
          <meta name="imp-ui-build-id" content="wd-v1">
          <link rel="stylesheet" href="${uiBase}/theme.css">
          <link rel="stylesheet" href="${uiBase}/boot.css">
          ${compCss}${wbCss}
          <style>html,body,#imp-root{margin:0;padding:0;inline-size:100%;block-size:100%;overflow:hidden;}</style>
          <script type="importmap">${buildImportMap(origin)}</script>
          <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(manifest)}</script>
        </head><body><div id="imp-root"></div>
        <script type="module">
          delete window.SharedWorker;
          import { mountWorkbench, createMemoryUrlDriver } from '/plugin-assets/workbench/${PSHA}/ui/dist/index.js';
          const sp = new URLSearchParams(location.search);
          const solo = sp.get('solo') === '1';
          const initView = sp.get('view') === 'agents' ? 'agents' : 'chat';
          const wb = mountWorkbench(document.getElementById('imp-root'), {
            url: createMemoryUrlDriver('?view=' + initView),
            connectEvents: true,
            loadPlugins: !solo,
            ...(solo ? {
              initialPages: [
                { id: 'chat', plugin: 'swarm', title: 'Chat', icon: 'message-circle', layout: 'pane', widget: 'swarm.feed', params: ['channel', 'q'] },
              ],
              initialPlugins: [
                { plugin: 'swarm', composer: { commandId: 'swarm.message.send', targetPageId: 'chat', supportsAttachments: false } },
              ],
            } : {}),
          });
          window.__wdWb = wb;
        </script></body></html>`;
        res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
        res.end(html);
        return;
      }
      if (p === '/api/events') {
        if (stallSse) {
          sseClients.add(res);
          res.on('close', () => sseClients.delete(res));
          return;
        }
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(': open\n\n');
        sseClients.add(res);
        res.on('close', () => sseClients.delete(res));
        res.write(`event: hello\ndata: ${JSON.stringify({
          store_id: 'default', store_uid: STORE_UID, schema_version: SCHEMA_VERSION,
          head_seq: headSeq, events_floor_seq: 0, max_gap: 2000, boot_id: 'wd-boot-1',
        })}\n\n`);
        res.write(`event: chrome_summary\ndata: ${JSON.stringify({
          seq: headSeq, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0,
          open_approvals: 0, active_tasks: 1, tasks: null,
        })}\n\n`);
        return;
      }
      if (p === '/api/boot') {
        sendApiJson(req, res, u.pathname + u.search, {
          as_of_seq: headSeq,
          store_uid: STORE_UID,
          schema_version: SCHEMA_VERSION,
          domain_revs: { models: modelsRev, plugins: 1, agents: 1, settings: 1, channels: 1, 'feed:main': 1, tasks: 1 },
          viewer_revs: {},
          chrome_summary: null,
          active_seed: null,
        }, { etag: `W/"boot:${STORE_UID}:${VIEWER_SCOPE}:1:0:boot000000000000"` });
        return;
      }
      if (p === '/api/read' && req.method === 'POST') {
        const raw = await readBody(req);
        const parsed = JSON.parse(raw) as Record<string, unknown>;
        const hitsPoolStop = flattenReads(parsed).some(
          (r) => (r['Node'] as { id?: string } | undefined)?.id === 'state:human:owner:swarm.pool.stopped',
        );
        if (hitsPoolStop) {
          poolStopReads++;
          if (denyPoolStop) {
            res.writeHead(403, { 'content-type': MIME['.json']! });
            res.end(JSON.stringify({ ok: false, code: 'E_PERMISSION_DENIED', error: 'permission denied' }));
            return;
          }
        }
        const snap = parsed['Snapshot'] as { reads?: Array<Record<string, unknown>> } | undefined;
        const payload = Array.isArray(snap?.reads)
          ? {
              Snapshot: {
                seq: headSeq, store_uid: STORE_UID, schema_version: SCHEMA_VERSION,
                events_floor_seq: 0, results: snap.reads.map(evalRead),
              },
            }
          : evalRead(parsed);
        sendApiJson(req, res, u.pathname + u.search, payload, {
          'x-imp-store-uid': STORE_UID,
          'x-imp-store-schema-version': String(SCHEMA_VERSION),
          'x-imp-store-seq': String(headSeq),
          'x-imp-store-floor-seq': '0',
        }, parsed, true);
        return;
      }
      if (p === '/api/models/catalog') {
        const etag = `W/"models:${STORE_UID}:${VIEWER_SCOPE}:${modelsRev}:0:cat0000000000000"`;
        sendApiJson(req, res, u.pathname + u.search, {
          models: catalogModels,
          default_model: catalogModels[0]?.id ?? null,
          source_plugins: catalogModels.length ? ['models'] : [],
        }, { etag, 'cache-control': 'private, no-cache' });
        return;
      }
      if (p === '/api/roles/pools') {
        sendApiJson(req, res, u.pathname + u.search, { enabled: false, pools: [] });
        return;
      }
      if (p === '/api/auth/status') {
        sendApiJson(req, res, u.pathname + u.search, { authenticated: true, principal: 'human:owner', kind: 'human', scope: 'owner' });
        return;
      }
      if (p === '/api/agents' && req.method === 'GET') {
        agentListCalls++;
        sendApiJson(req, res, u.pathname + u.search, {
          ok: true,
          agents: agentsListOverride ?? [],
          agent_types: [
            { id: 'lead', label: 'Lead', ui_order: 1 },
            { id: 'worker', label: 'Worker', ui_order: 2 },
          ],
        });
        return;
      }
      const agMatch = /^\/api\/agents\/([^/]+)$/.exec(p);
      if (agMatch) {
        const id = decodeURIComponent(agMatch[1]!);
        const node = nodes.find((n) => n.id === `agent:${id}`);
        if (!node) { res.writeHead(404); res.end('{"error":"not found"}'); return; }
        if (req.method === 'GET') {
          agentGetCalls++;
          sendApiJson(req, res, u.pathname + u.search, {
            store_id: 'default',
            principal: id,
            agent: {
              id, actor_id: node.id, tags: node.tags, version: node.version, updated_at: node.updated_at,
              spec: node.body['spec'], meta: node.body['meta'],
            },
            roles: ['lead', 'worker'],
            agent_types: [
              { id: 'lead', label: 'Lead', description: '', ui_order: 1 },
              { id: 'worker', label: 'Worker', description: '', ui_order: 2 },
            ],
          });
          return;
        }
        if (req.method === 'PATCH') {
          const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
          patches.push({ id, body });
          const nextSpec = { ...(node.body['spec'] as Record<string, unknown>), ...body };
          sendApiJson(req, res, u.pathname + u.search, {
            ok: true, principal: id,
            agent: { id, actor_id: node.id, tags: node.tags, version: node.version + 1, updated_at: Date.now(), spec: nextSpec, meta: node.body['meta'] },
          });
          return;
        }
      }
      if (p === '/api/feed') {
        sendApiJson(req, res, u.pathname + u.search, { channel: 'main', posts: [], edges: [], has_more: false, next_cursor: null });
        return;
      }
      if (p === '/api/channels') {
        sendApiJson(req, res, u.pathname + u.search, { channels: [] });
        return;
      }
      if (p === '/api/waiting') {
        sendApiJson(req, res, u.pathname + u.search, { items: [], count: 0 });
        return;
      }
      if (p === '/api/inbox') {
        sendApiJson(req, res, u.pathname + u.search, { ok: true, store_id: 'default', pending_count: 0, by_kind: {}, count: 0, items: [] });
        return;
      }
      if (p === '/api/settings') {
        sendApiJson(req, res, u.pathname + u.search, { file: '', base_hash: 'h1', pending_restart_keys: [], allow_restart: false, unmodeled_sections: [], sections: [] });
        return;
      }
      if (p === '/api/mvp/plugins') {
        sendApiJson(req, res, u.pathname + u.search, manifest);
        return;
      }
      if (p === '/api/attachments/sources') {
        sendApiJson(req, res, u.pathname + u.search, { ok: true, sources: [] });
        return;
      }
      if (p === '/api/version') {
        sendApiJson(req, res, u.pathname + u.search, { ui_version: 'wd-v1', asset_manifest_hash: HASH, schema_version: SCHEMA_VERSION });
        return;
      }
      if (p.startsWith(`/assets/${HASH}/`)) {
        const file = resolveUiAsset(decodeURIComponent(p.slice(`/assets/${HASH}/`.length)));
        if (file && existsSync(file)) {
          res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
          res.end(readFileSync(file));
          return;
        }
      }
      const swPfx = `/plugin-assets/swarm/${PSHA}/ui/dist/`;
      if (p.startsWith(swPfx)) {
        const file = resolve(SWARM_DIST, decodeURIComponent(p.slice(swPfx.length)));
        if (file.startsWith(`${SWARM_DIST}/`) && existsSync(file)) {
          res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
          res.end(readFileSync(file));
          return;
        }
      }
      const wbDistPfx = `/plugin-assets/workbench/${PSHA}/ui/dist/`;
      if (p.startsWith(wbDistPfx)) {
        const file = resolve(WB_DIST, decodeURIComponent(p.slice(wbDistPfx.length)));
        if (file.startsWith(`${WB_DIST}/`) && existsSync(file)) {
          res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
          res.end(readFileSync(file));
          return;
        }
      }
      const wbPfx = `/plugin-assets/workbench/${PSHA}/ui/`;
      if (p.startsWith(wbPfx)) {
        const file = resolve(WB_UI, decodeURIComponent(p.slice(wbPfx.length)));
        if (file.startsWith(`${WB_UI}/`) && existsSync(file)) {
          res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
          res.end(readFileSync(file));
          return;
        }
      }
      res.writeHead(404);
      res.end('not found');
    });

    await new Promise<void>((r) => server.listen(0, '127.0.0.1', () => r()));
    origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    profileDir = mkdtempSync(join(resolveTmpParent(), 'imp-t6989-'));
    chrome = spawn(CHROME_BIN, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
    ], { stdio: ['ignore', 'ignore', 'pipe'] });
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      chrome.stderr!.on('data', (d) => {
        buf += String(d);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) res(m[1]!);
      });
      chrome.once('exit', (code) => rej(new Error(`Chrome exited early: ${code}`)));
    });
    const targets = await (await fetch(`http://127.0.0.1:${new URL(wsUrl).port}/json/list`)).json() as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const ws = new WebSocket(targets.find((t) => t.type === 'page')!.webSocketDebuggerUrl);
    await new Promise<void>((r) => ws.addEventListener('open', () => r(), { once: true }));
    let seq = 0;
    const pend = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    const errors: string[] = [];
    ws.addEventListener('message', (msg) => {
      const m = JSON.parse(String(msg.data)) as {
        id?: number; method?: string; params?: Record<string, unknown>;
        result?: Record<string, unknown>; error?: { message: string };
      };
      if (m.id && pend.has(m.id)) {
        const p = pend.get(m.id)!;
        pend.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        errors.push(JSON.stringify(m.params));
      }
    });
    const send = (method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pend.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const ev = async <T>(expression: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, ev, errors, close: () => ws.close() };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
    await send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    for (const r of sseClients) { try { r.end(); } catch {} }
    try {
      await stopChromeAndCleanProfile(chrome, profileDir);
    } finally {
      if (server) await new Promise<void>((r) => server.close(() => r()));
    }
  });

  const waitUntil = async (pred: () => Promise<boolean> | boolean, label: string, ms = 10_000): Promise<void> => {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      if (await pred()) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`timed out waiting for ${label}`);
  };

  it('dedups & projects boot actor/agent read, keeps Agents wire <150 KB gz with 0 TableQuery(models), refreshes on SSE domain_rev, and lazily hydrates edit spec', async (tc) => {
    // Sanity: confirm seeded models table & unprojected actors are genuinely huge.
    const rawModelsGz = gzipSync(Buffer.from(JSON.stringify(modelRows))).length;
    assert.ok(rawModelsGz > 900_000, `expected >900 KB gz models fixture, got ${rawModelsGz}`);
    const unprojActorsGz = gzipSync(Buffer.from(JSON.stringify(evalRead({ Nodes: { any_tags: ['actor', 'agent'] } })))).length;
    assert.ok(unprojActorsGz > 100_000, `expected >100 KB gz unprojected actors fixture, got ${unprojActorsGz}`);

    await cdp.send('Page.navigate', { url: `${origin}/` });
    await waitUntil(
      () => cdp.ev<boolean>(`Boolean(window.__wdWb && document.querySelector('[data-surface="swarm.feed"]') && window.__wdWb.state.sync.peek().phase === 'live')`),
      'workbench + swarm.feed live boot',
    );
    await new Promise((r) => setTimeout(r, 300));

    // 1. Boot POST /api/read assertions.
    const bootReads = apiLogs.filter((l) => l.method === 'POST' && l.url.startsWith('/api/read'));
    const bootSubReads = bootReads.flatMap((l) => flattenReads(l.reqBody ?? {}));
    const bootActorReads = bootSubReads.filter(isActorRead);
    assert.equal(bootActorReads.length, 1, `expected 1 boot actor/agent read, got ${JSON.stringify(bootActorReads)}`);
    assert.deepEqual(bootActorReads[0], {
      Nodes: { any_tags: ['actor', 'agent'], omit_body: EXPECTED_ACTOR_OMIT, limit: 201 },
    });
    for (const r of bootReads) {
      assert.equal(r.respText?.includes('PROMPT_SENTINEL_'), false, 'boot /api/read must not ship spec.prompt');
      assert.equal(r.respText?.includes('SYSPROMPT_SENTINEL_'), false, 'boot /api/read must not ship spec.system_prompt');
      assert.equal(r.respText?.includes('FULL_LEAD_SPEC_DESCRIPTION'), false, 'boot /api/read must not ship spec.description');
    }
    const bootReadGz = bootReads.reduce((a, b) => a + b.gzBytes, 0);
    tc.diagnostic(`boot /api/read gz=${bootReadGz}B (unprojected single actors gz=${unprojActorsGz}B)`);
    assert.ok(bootReadGz < 30_000, `expected boot /api/read < 30 KB gz, got ${bootReadGz}`);

    // 2. Navigate to Agents view.
    const beforeAgentsIdx = apiLogs.length;
    await cdp.ev(`window.__wdWb.dispatcher.dispatch('workbench.navigate', { view: 'agents' })`);
    await waitUntil(
      () => cdp.ev<boolean>(`Boolean(document.querySelector('[data-surface="swarm.agents"] imp-select[data-agent-id="lead"]'))`),
      'swarm.agents roster mounted with lead row',
    );
    await waitUntil(
      () => apiLogs.slice(beforeAgentsIdx).some((l) => l.url.startsWith('/api/models/catalog')),
      'initial /api/models/catalog fetch',
    );
    await new Promise((r) => setTimeout(r, 250));

    const agentsLogs = apiLogs.slice(beforeAgentsIdx);
    const agentsReads = agentsLogs.filter((l) => l.method === 'POST' && l.url.startsWith('/api/read'));
    const agentsSubReads = agentsReads.flatMap((l) => flattenReads(l.reqBody ?? {}));
    const modelTableQueries = agentsSubReads.filter(
      (r) => (r['TableQuery'] as { table?: string } | undefined)?.table === 'models',
    );
    assert.equal(modelTableQueries.length, 0, 'Agents mount must issue 0 TableQuery(models)');
    assert.equal(agentsSubReads.filter(isActorRead).length, 0, 'Agents mount must reuse boot actor/agent query');
    const pluginTq = agentsSubReads.find((r) => (r['TableQuery'] as { table?: string } | undefined)?.table === 'plugins');
    assert.ok(pluginTq, 'expected bounded plugins TableQuery');
    assert.equal((pluginTq['TableQuery'] as { query?: { limit?: number } }).query?.limit, 201);
    const taskRead = agentsSubReads.find((r) => (r['Nodes'] as { any_tags?: string[] } | undefined)?.any_tags?.includes('task'));
    assert.deepEqual(taskRead, {
      Nodes: {
        any_tags: ['review', 'task'],
        omit_body: ['acceptance', 'description', 'file_scopes'],
        limit: 51,
        order_by: 'updated_at_desc',
      },
    });
    assert.equal(
      agentsSubReads.some((r) => (r['Nodes'] as { tags?: string[] } | undefined)?.tags?.includes('message')),
      false,
      'live Agents roster must defer message query until detail open',
    );
    assert.equal(
      agentsSubReads.some((r) => (r['Nodes'] as { any_tags?: string[] } | undefined)?.any_tags?.includes('goal')),
      false,
      'Agents roster must defer goal query until detail open',
    );

    const agentsWireGz = agentsLogs.reduce((a, b) => a + b.gzBytes, 0);
    tc.diagnostic(`agents roster API wire gz=${agentsWireGz}B (models table alone=${rawModelsGz}B)`);
    assert.ok(agentsWireGz < 150_000, `expected Agents roster API wire < 150 KB gz, got ${agentsWireGz}`);

    // Scalar spec.model stays intact on roster even with heavy spec fields projected out.
    const leadModel = await cdp.ev<string>(`document.querySelector('[data-surface="swarm.agents"] imp-select[data-agent-id="lead"]').value`);
    assert.equal(leadModel, 'model-alpha');

    // 3. Live SSE domain_rev bump for `models` refreshes catalog & UI with 0 TableQuery('models').
    const catHitsBefore = apiLogs.filter((l) => l.url.startsWith('/api/models/catalog')).length;
    modelsRev = 2;
    headSeq = 101;
    catalogModels = [];
    sendSse('domain_rev', {
      store_id: 'default',
      store_uid: STORE_UID,
      as_of_seq: headSeq,
      revs: { models: modelsRev },
    });
    await waitUntil(
      () => cdp.ev<boolean>(`document.querySelector('[data-surface="swarm.agents"] imp-select[data-agent-id="lead"]')?.dataset?.emptyCatalog === 'true'`),
      'Agents UI reflects SSE domain_rev models update',
    );
    assert.ok(apiLogs.filter((l) => l.url.startsWith('/api/models/catalog')).length > catHitsBefore);
    const allModelTqs = apiLogs
      .filter((l) => l.method === 'POST' && l.url.startsWith('/api/read'))
      .flatMap((l) => flattenReads(l.reqBody ?? {}))
      .filter((r) => (r['TableQuery'] as { table?: string } | undefined)?.table === 'models');
    assert.equal(allModelTqs.length, 0, 'still 0 TableQuery(models) after domain_rev refresh');

    // 4. Open Edit on lead -> lazily fetches GET /api/agents/lead and populates omitted spec.description.
    await cdp.ev(`(() => {
      const host = document.querySelector('[data-surface="swarm.agents"]');
      host.querySelector('[data-action="agent-menu"][data-agent-id="lead"]').click();
    })()`);
    await waitUntil(
      () => cdp.ev<boolean>(`Boolean(document.querySelector('imp-menu[data-part="agent-row-menu"]')?.open)`),
      'agent row menu open',
    );
    await cdp.ev(`document.querySelector('imp-menu[data-part="agent-row-menu"]').invokeItem('edit')`);
    await waitUntil(
      () => cdp.ev<boolean>(`document.querySelector('imp-dialog[data-part="agent-form-dialog"] [data-field="description"]')?.value === 'FULL_LEAD_SPEC_DESCRIPTION'`),
      'edit dialog hydrated omitted spec.description from GET /api/agents/lead',
    );
    assert.equal(agentGetCalls, 1);
    await cdp.ev(`document.querySelector('imp-dialog[data-part="agent-form-dialog"] form').requestSubmit()`);
    await waitUntil(() => patches.length === 1, 'PATCH /api/agents/lead submitted');
    assert.equal(patches[0]!.body['description'], 'FULL_LEAD_SPEC_DESCRIPTION');
    assert.equal(patches[0]!.body['cwd'], '/work/lead');

    // 5. Opening agent detail lazily triggers bounded (limit: 25 -> 26) message & goal queries, still < 150 KB gz total.
    const beforeDetailIdx = apiLogs.length;
    await cdp.ev(`window.__wdWb.dispatcher.dispatch('workbench.navigate', { view: 'agents', agent: 'lead' })`);
    await waitUntil(
      () => apiLogs.slice(beforeDetailIdx).some((l) =>
        l.method === 'POST' && l.url.startsWith('/api/read')
        && flattenReads(l.reqBody ?? {}).some((r) => (r['Nodes'] as { any_tags?: string[] } | undefined)?.any_tags?.includes('goal')),
      ),
      'lazy goal query on agent detail open',
    );
    const detailSubReads = apiLogs.slice(beforeDetailIdx)
      .filter((l) => l.method === 'POST' && l.url.startsWith('/api/read'))
      .flatMap((l) => flattenReads(l.reqBody ?? {}));
    const msgRead = detailSubReads.find((r) => (r['Nodes'] as { tags?: string[] } | undefined)?.tags?.includes('message'));
    const goalRead = detailSubReads.find((r) => (r['Nodes'] as { any_tags?: string[] } | undefined)?.any_tags?.includes('goal'));
    assert.deepEqual(msgRead, { Nodes: { tags: ['message'], limit: 26, order_by: 'updated_at_desc' } });
    assert.deepEqual(goalRead, { Nodes: { any_tags: ['goal'], limit: 26, order_by: 'updated_at_desc' } });
    const detailWireGz = apiLogs.slice(beforeDetailIdx).reduce((a, b) => a + b.gzBytes, 0);
    tc.diagnostic(`agents detail API wire gz=${detailWireGz}B (roster+detail=${agentsWireGz + detailWireGz}B)`);
    assert.ok(agentsWireGz + detailWireGz < 150_000, `expected roster+detail < 150 KB gz, got ${agentsWireGz + detailWireGz}`);

    assert.deepEqual(cdp.errors, []);
  });

  it('excludes non-actor nodes tagged `agent` (task-459) from shell boot mention candidates', async () => {
    cdp.errors.length = 0;
    await cdp.send('Page.navigate', { url: `${origin}/?solo=1` });
    await waitUntil(
      () => cdp.ev<boolean>(`Boolean(window.__wdWb && window.__wdWb.state.sync.peek().phase === 'live' && window.__wdWb.state.node('agent:lead').peek() && window.__wdWb.state.node('task-459').peek())`),
      'solo workbench live with lead + task-459 loaded',
    );
    await new Promise((r) => setTimeout(r, 150));
    const check = await cdp.ev<{ hasLead: boolean; hasTask459: boolean; dbg: string }>(`(async () => {
      const box = document.querySelector('imp-omnibox');
      const inp = box?.inputElement;
      if (!box || !inp) throw new Error('omnibox input not found');
      const query = async (text) => {
        inp.focus();
        inp.value = text;
        inp.setSelectionRange(text.length, text.length);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await new Promise((r) => setTimeout(r, 120));
        return [...box.querySelectorAll('[data-part="option"]')].map((e) => (e.textContent || '').trim());
      };
      const leadRows = await query('@lead');
      const taskRows = await query('@task-459');
      return {
        hasLead: leadRows.some((s) => s.includes('lead')),
        hasTask459: taskRows.some((s) => s.includes('task-459')),
        dbg: JSON.stringify({ disabled: box.disabled, hidden: box.hidden, mode: box.dataset.mode, view: window.__wdWb.view?.peek?.(), leadRows, taskRows, pop: box.querySelector('[data-part="popup"]')?.textContent?.slice(0, 200) }),
      };
    })()`);
    assert.equal(check.hasLead, true, `expected @lead in solo shell mentions: ${check.dbg}`);
    assert.equal(check.hasTask459, false, `non-actor task-459 tagged agent must not appear in shell mentions: ${check.dbg}`);
    assert.deepEqual(cdp.errors, []);
  });

  it('populates Agents from active lease:actor:* peers, replaces cleanly on SSE resync without reading swarm.pool.stopped, and empties on release', async () => {
    const t0 = Date.now();
    const prevCatalog = catalogModels;
    const prevListCalls = agentListCalls;
    cdp.errors.length = 0;
    poolStopReads = 0;
    denyPoolStop = true;
    catalogModels = [{ id: 'model-alpha', label: 'Model Alpha', source_plugin: 'models', provider: 'local' }];
    modelsRev++;
    nodesOverride = [
      {
        id: 'lease:actor:lead', tags: ['lease'], owner: 'agent:lead', version: 1, updated_at: t0 - 200,
        body: { holder_principal: 'agent:lead', holder_boot_id: 'boot_lead', fencing_token: 1, acquired_at_ms: t0 - 1000, expires_at_ms: t0 + 60_000, ttl_ms: 30_000 },
      },
      {
        id: 'lease:store:after_loop', tags: ['lease'], owner: 'store', version: 1, updated_at: t0,
        body: { holder_principal: 'agent:store', holder_boot_id: 'boot_s', fencing_token: 1, acquired_at_ms: t0, expires_at_ms: t0 + 60_000, ttl_ms: 30_000 },
      },
      {
        id: 'lease:actor:expired', tags: ['lease'], owner: 'agent:expired', version: 1, updated_at: t0 - 60_000,
        body: { holder_principal: 'agent:expired', holder_boot_id: 'boot_e', fencing_token: 1, acquired_at_ms: t0 - 90_000, expires_at_ms: t0 - 1000, ttl_ms: 30_000 },
      },
      {
        id: 'lease:actor:done', tags: ['lease', 'status:completed'], owner: 'agent:done', version: 1, updated_at: t0,
        body: { holder_principal: 'agent:done', holder_boot_id: 'boot_d', fencing_token: 1, acquired_at_ms: t0, expires_at_ms: t0 + 60_000, ttl_ms: 30_000 },
      },
    ];
    try {
      // Cold load /?view=agents on a fresh lease-only store (0 actor/agent nodes).
      await cdp.send('Page.navigate', { url: `${origin}/?inst=wd-lease-1&view=agents` });
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          return sa?.dataset?.loadState === 'content' && sa.querySelectorAll('.swarm-agent-row').length === 1;
        })()`),
        'lease-only @lead populates on cold /?view=agents',
      );
      const coldText = await cdp.ev<string>(`document.querySelector('[data-surface="swarm.agents"]')?.innerText ?? ''`);
      assert.match(coldText, /@lead/);
      assert.doesNotMatch(coldText, /after_loop|expired|done/);
      assert.equal(agentListCalls, prevListCalls, 'live SSE lease-only boot must not hit GET /api/agents fallback');
      assert.equal(poolStopReads, 0, 'disabled role pools must not read state:human:owner:swarm.pool.stopped');

      // Switching Chat -> Agents on a fresh lease-only session also populates without manual refresh.
      await cdp.send('Page.navigate', { url: `${origin}/?inst=wd-lease-2&view=chat` });
      await waitUntil(
        () => cdp.ev<boolean>(`Boolean(window.__wdWb && window.__wdWb.state.sync.peek().phase === 'live')`),
        'lease-only chat session live',
      );
      await cdp.ev(`window.__wdWb.dispatcher.dispatch('workbench.navigate', { view: 'agents' })`);
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          return sa?.dataset?.loadState === 'content' && sa.querySelectorAll('.swarm-agent-row').length === 1 && /@lead/.test(sa.innerText);
        })()`),
        'lease-only @lead populates on Chat -> Agents switch',
      );
      assert.equal(agentListCalls, prevListCalls, 'Chat -> Agents on live SSE must not hit GET /api/agents fallback');

      // Real agent:lead registers and SSE triggers resync while swarm.pool.stopped would 403.
      headSeq += 10;
      nodesOverride = [
        ...nodesOverride,
        {
          id: 'agent:lead', tags: ['actor', 'agent', 'role:lead', 'standing'], owner: 'agent:lead', version: 1, updated_at: Date.now(),
          body: { spec: { role: 'lead', model: 'model-alpha', keep_alive: true }, meta: { status: 'idle' }, heartbeat_ms: Date.now() },
        },
      ];
      sendSse('resync', { store_id: 'default', store_uid: STORE_UID, schema_version: SCHEMA_VERSION, head_seq: headSeq, reason: 'gap_exceeded' });
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          const sel = sa?.querySelector('imp-select[data-agent-id="lead"]');
          return sa?.querySelectorAll('.swarm-agent-row').length === 1 && sel?.value === 'model-alpha';
        })()`),
        'real agent:lead replaces lease-only row with 0 duplicates on SSE resync',
      );
      assert.equal(poolStopReads, 0, 'resync must not read state:human:owner:swarm.pool.stopped when pools are disabled');

      // Remove real actor and release lease -> genuine empty state (no stuck spinner).
      headSeq += 10;
      nodesOverride = [
        {
          id: 'lease:actor:lead', tags: ['lease'], owner: 'agent:lead', version: 2, updated_at: Date.now(),
          body: { holder_principal: 'agent:lead', holder_boot_id: '', fencing_token: 1, acquired_at_ms: t0 - 1000, expires_at_ms: 0, ttl_ms: 30_000 },
        },
      ];
      sendSse('resync', { store_id: 'default', store_uid: STORE_UID, schema_version: SCHEMA_VERSION, head_seq: headSeq, reason: 'gap_exceeded' });
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          return sa?.dataset?.loadState === 'empty' && /No agents connected/.test(sa.innerText);
        })()`),
        'released lease settles to genuine No agents connected empty state',
      );
      assert.deepEqual(cdp.errors, []);
    } finally {
      nodesOverride = null;
      denyPoolStop = false;
      catalogModels = prevCatalog;
    }
  });

  it('populates Agents (and settles genuine empty state) via GET /api/agents fallback when SSE is stalled', async () => {
    const t0 = Date.now();
    cdp.errors.length = 0;
    stallSse = true;
    agentsListOverride = [
      {
        id: 'lead', actor_id: 'agent:lead', owner: 'agent:lead', role: 'lead', model: 'model-alpha',
        tags: ['actor', 'agent', 'role:lead', 'standing'],
        spec: { role: 'lead', model: 'model-alpha', keep_alive: true },
        meta: { status: 'idle' }, heartbeat_ms: t0, version: 2, updated_at: t0,
      },
    ];
    try {
      await cdp.send('Page.navigate', { url: `${origin}/?inst=wd-nosse-1&view=agents` });
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          return sa?.dataset?.loadState === 'content' && /@lead/.test(sa.innerText);
        })()`),
        'stalled SSE populates @lead via GET /api/agents fallback',
      );

      agentsListOverride = [];
      await cdp.send('Page.navigate', { url: `${origin}/?inst=wd-nosse-2&view=agents` });
      await waitUntil(
        () => cdp.ev<boolean>(`(() => {
          const sa = document.querySelector('[data-surface="swarm.agents"]');
          return sa?.dataset?.loadState === 'empty' && /No agents connected/.test(sa.innerText);
        })()`),
        'stalled SSE settles genuine empty store to No agents connected',
      );
      assert.deepEqual(cdp.errors, []);
    } finally {
      stallSse = false;
      agentsListOverride = null;
      for (const r of [...sseClients]) { try { r.end(); } catch {} }
    }
  });
});
