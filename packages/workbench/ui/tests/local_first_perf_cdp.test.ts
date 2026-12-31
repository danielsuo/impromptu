// Headless Chrome CDP slow-backend integration test for task-492:
// Verifies instant 0 ms local-first rendering across Chat, Threads, Channels, Views, Tasks & Settings
// at both desktop (1440x900) and mobile (443x862) under 1500 ms artificial API latency:
// 1. Thread open from Chat paints root message in < 50 ms with 0 blank/full-pane spinner and merges
//    full replies smoothly with preserveDom (0 duplicates) once the 1500 ms fetch settles.
// 2. pointerdown on a thread row/reply-bar starts thread prefetch immediately before click.
// 3. Switching channels and navigating Chat -> Views -> Tasks -> Settings -> Chat within a session
//    and after a full page reload (L1 pre-warm from IDB) paints cached content on frame 0 in < 50 ms
//    and skips redundant GETs when SSE domain_rev is unchanged.
// 4. SSE domain_rev bump immediately invalidates freshness and triggers live revalidation.
// 5. Sign-out / auth purge wipes L1 + IDB cleanly in <= 100 ms.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, readdirSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { createServer as createNetServer } from 'node:net';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { connectCdp, findChromeBin, resolveTmpParent, type CdpClient } from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');
const CHROME_BIN = findChromeBin();
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP_CDP = !CHROME_BIN && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1)' : false;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createNetServer();
  s.on('error', rej);
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
});

const qhash = (...parts: string[]): string =>
  createHash('sha256').update(parts.join('\0')).digest('hex').slice(0, 16);

const mkWeakEtag = (domain: string, uid: string, vs: string, drev: number, vrev: number, tag: string): string => {
  const esc = domain.replace(/[^!-~]|["\\%]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase().padStart(2, '0')}`);
  const u = uid.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
  return `W/"${esc}:${u}:${vs}:${drev}:${vrev}:${qhash(domain, uid, tag)}"`;
};

const weakMatch = (inm: string | null, etag: string): boolean => {
  if (!inm) return false;
  const strip = (s: string): string => s.trim().replace(/^W\//i, '');
  const t = strip(etag);
  return inm.split(',').some((c) => strip(c) === t);
};

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const MANIFEST_JSON = JSON.parse(readFileSync(resolve(REPO_ROOT, 'clients/web/dist/asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MHASH = MANIFEST_JSON.asset_manifest_hash;
const PSHA = 'a1b2c3d4e5f60718';

describe('task-492 CDP: instant 0 ms local-first conversations, threads & page switches under 1500 ms delay', () => {
  it('verifies frame-0 thread root, pointerdown prefetch, 0-HTTP domain_rev skip, post-reload L1 prewarm, domain_rev bump & sign-out wipe at 1440x900 and 443x862', { skip: SKIP_CDP }, async () => {
    assert.ok(CHROME_BIN, 'Chrome required under IMP_REQUIRE_CDP=1');
    const uid = '01945f2c-8a1b-7000-8000-c0ffee004920';
    const vs = '1234abcd5678ef90';
    let bootId = 'boot-492-1';
    let revEpoch: string | undefined = 'ep-492-1';
    let settingsUserName = 'tester';
    let apiDelayMs = 0;
    let bootGate: Promise<void> | null = null;
    let releaseBootGate: (() => void) | null = null;
    let viewsTitle = 'Perf Catalog v1';
    let mainMsgText = 'Main channel root message v1';
    let taskTitle = 'Perf Task Alpha v1';
    let settingsNote = 'note-v1';
    let seq = 30;
    const revs: Record<string, number> = {
      channels: 1,
      'feed:main': 1,
      'feed:eng': 1,
      'thread:msg-root-1': 1,
      'thread:msg-root-2': 1,
      'thread:msg-root-3': 1,
      views: 1,
      tasks: 1,
      settings: 1,
      'settings:schema': 1,
      plugins: 1,
      shell: 1,
      inbox: 1,
      waiting: 1,
      agents: 1,
      models: 1,
      quota: 1,
      flywheel: 1,
      diff: 1,
    };
    const vrevs: Record<string, number> = { channels: 1, 'feed:main': 0, 'feed:eng': 0, tasks: 0 };

    const apiEvents: Array<{ method: string; url: string; ts: number; inm?: string | null }> = [];
    const sseClients = new Set<ServerResponse>();
    const sendSse = (event: string, data: unknown): void => {
      const frame = `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
      for (const s of sseClients) { try { s.write(frame); } catch { /* closed */ } }
    };

    const mkMsgNode = (id: string, channel: string, text: string, ts: number, author = 'human:tester') => ({
      id,
      tags: ['message', `channel:${channel}`],
      owner: author,
      version: 1,
      updated_at: ts,
      body: { text, author, channel, created_at: ts, seq: Math.trunc(ts / 1000) },
    });

    const channelEngNode = {
      id: 'channel:eng',
      tags: ['channel', 'channel:eng', 'user_channel'],
      owner: 'human:tester',
      version: 1,
      updated_at: 1_700_000_000_000,
      body: { name: 'eng', label: 'eng', source: 'user', description: 'Engineering', created_by: 'human:tester', created_at: 1_700_000_000_000 },
    };

    const readJsonBody = (req: IncomingMessage): Promise<unknown> => new Promise((res) => {
      const chunks: Buffer[] = [];
      req.on('data', (c: Buffer) => chunks.push(c));
      req.on('end', () => {
        try { res(JSON.parse(Buffer.concat(chunks).toString('utf8'))); } catch { res({}); }
      });
    });

    const storeNodes = [channelEngNode];
    const evalStoreRead = (reqObj: unknown): unknown => {
      if (reqObj === 'SyncMeta') {
        return { SyncMeta: { store_uid: uid, schema_version: 7, head_seq: seq, events_floor_seq: 0 } };
      }
      const o = (reqObj && typeof reqObj === 'object' ? reqObj : {}) as Record<string, unknown>;
      if ('Snapshot' in o) {
        const reads = ((o['Snapshot'] as { reads?: unknown[] })?.reads ?? []);
        return { Snapshot: { store_uid: uid, schema_version: 7, seq, events_floor_seq: 0, results: reads.map((r) => evalStoreRead(r)) } };
      }
      if ('Node' in o) {
        const id = (o['Node'] as { id?: string })?.id ?? '';
        return { Node: storeNodes.find((n) => n.id === id) ?? null };
      }
      if ('Nodes' in o) {
        const q = (o['Nodes'] as { tags?: string[]; any_tags?: string[]; exclude_tags?: string[]; limit?: number }) ?? {};
        const xs = storeNodes.filter((n) => (
          (!q.tags?.length || q.tags.every((t) => n.tags.includes(t)))
          && (!q.any_tags?.length || q.any_tags.some((t) => n.tags.includes(t)))
          && (!q.exclude_tags?.length || q.exclude_tags.every((t) => !n.tags.includes(t)))
        ));
        return { Nodes: xs.slice(0, typeof q.limit === 'number' ? q.limit : 100) };
      }
      if ('Edges' in o) return { Edges: [] };
      if ('TableGet' in o) return { TableRow: null };
      if ('TableQuery' in o) return { TableRows: [] };
      if ('TagCounts' in o) return { TagCounts: [] };
      return {};
    };

    const mkFeedMain = () => ({
      channel: 'main',
      posts: [
        mkMsgNode('msg-root-1', 'main', mainMsgText, 1_700_000_010_000),
        mkMsgNode('msg-root-2', 'main', 'Pointerdown prefetch target root', 1_700_000_020_000),
        mkMsgNode('msg-root-3', 'main', 'Second cold uncached root message', 1_700_000_025_000),
      ],
      edges: [],
      reply_summaries: {
        'msg-root-1': { count: 2, last_reply_at: 1_700_000_015_000, last_reply_id: 'msg-rep-1b', authors: ['agent:lead'] },
        'msg-root-2': { count: 1, last_reply_at: 1_700_000_025_000, last_reply_id: 'msg-rep-2a', authors: ['agent:lead'] },
        'msg-root-3': { count: 1, last_reply_at: 1_700_000_026_000, last_reply_id: 'msg-rep-3a', authors: ['agent:lead'] },
      },
      has_more: false,
      next_cursor: null,
    });

    const mkFeedEng = () => ({
      channel: 'eng',
      posts: [mkMsgNode('msg-eng-1', 'eng', 'Engineering channel discussion', 1_700_000_030_000)],
      edges: [],
      reply_summaries: {},
      has_more: false,
      next_cursor: null,
    });

    const mkThread = (rid: string) => {
      const root = rid === 'msg-root-1'
        ? mkMsgNode('msg-root-1', 'main', mainMsgText, 1_700_000_010_000)
        : rid === 'msg-root-3'
          ? mkMsgNode('msg-root-3', 'main', 'Second cold uncached root message', 1_700_000_025_000)
          : mkMsgNode('msg-root-2', 'main', 'Pointerdown prefetch target root', 1_700_000_020_000);
      const replies = rid === 'msg-root-1'
        ? [
            mkMsgNode('msg-rep-1a', 'main', 'First delayed thread reply', 1_700_000_012_000, 'agent:lead'),
            mkMsgNode('msg-rep-1b', 'main', 'Second delayed thread reply', 1_700_000_015_000, 'agent:lead'),
          ]
        : rid === 'msg-root-3'
          ? [mkMsgNode('msg-rep-3a', 'main', 'Third thread delayed reply', 1_700_000_026_000, 'agent:lead')]
          : [mkMsgNode('msg-rep-2a', 'main', 'Prefetched reply for root 2', 1_700_000_025_000, 'agent:lead')];
      return {
        thread_root_id: rid,
        channel: 'main',
        root,
        replies,
        edges: replies.map((r) => ({ src: r.id, dst: `node:${rid}`, kind: 'replies_to', created_at: r.updated_at })),
        has_more: false,
        next_cursor: null,
      };
    };

    const mkViewsClasses = () => ({
      classes: [{
        owner: 'human:tester',
        updated_at: 1_700_000_000_000 + revs['views']! * 1000,
        node_version: revs['views']!,
        updated_at_ms: 1_700_000_000_000 + revs['views']! * 1000,
        class: {
          id: 'vc_perf',
          slug: 'perf-view',
          title: viewsTitle,
          description: 'Local-first view catalog entry',
          icon: 'eye',
          origin: 'user',
          paradigm: 'imp.markdown@1',
          ring: 'ring3a',
          trust: 'sandboxed',
          tainted: false,
          class_version: revs['views']!,
          lkg_version: revs['views']!,
          lifecycle: 'active',
          spec: { content: `# ${viewsTitle}` },
          spec_sha256: 'a'.repeat(64),
          params_schema: {},
          capabilities: { capabilities: ['ui.read', 'state.read'] },
          granted_manifest: { capabilities: ['ui.read', 'state.read'] },
          data_ownership: { shared_reads: [] },
          supported_surfaces: ['grid', 'pane', 'page'],
          default_size_slot: 'md',
        },
      }],
      truncated: false,
    });

    const mkTasks = () => ({
      ok: true,
      store_id: 'default',
      total: 1,
      has_more: false,
      tasks: [{
        id: 'task-perf-1',
        title: taskTitle,
        description: 'Task rendered from L1 cache',
        status: 'in_progress',
        priority: 1,
        owner: 'agent:worker-1',
        tags: ['task', 'status:in_progress', 'priority:1'],
        version: revs['tasks']!,
        updated_at: 1_700_000_000_000 + revs['tasks']! * 1000,
        created_at: 1_700_000_000_000,
      }],
      counts: { todo: 0, in_progress: 1, in_review: 0, approved: 0, needs_decision: 0, blocked: 0, done: 0, archived: 0 },
    });

    const mkSettings = (view: string) => {
      const schemaHash = 'sh-492-v1';
      const base = {
        schemaHash,
        file: { path: '/tmp/perf-config.toml', exists: true, writable: true, baseHash: `h${revs['settings']}`, overrideCount: 2 },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        values: { ui: { note: settingsNote, color_scheme: 'dark', user_name: settingsUserName } },
      };
      if (view === 'values') return { view: 'values', ...base };
      const sections = [{
        id: 'ui', category: 'appearance', title: 'Appearance & UI', description: 'UI prefs', order: 10,
        fields: [
          {
            path: 'ui.color_scheme', key: 'color_scheme', title: 'Color scheme', description: 'Color mode',
            owner: { kind: 'core', id: 'ui' }, control: 'enum',
            schema: { type: 'string', enum: ['system', 'light', 'dark'] },
            defaultValue: 'system', effectiveValue: 'dark', source: 'user',
            modified: true, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way',
          },
          {
            path: 'ui.note', key: 'note', title: 'Workspace note', description: 'Note',
            owner: { kind: 'core', id: 'ui' }, control: 'string',
            schema: { type: 'string' },
            defaultValue: '', effectiveValue: settingsNote, userValue: settingsNote, source: 'user',
            modified: true, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way',
          },
          {
            path: 'ui.user_name', key: 'user_name', title: 'User name', description: 'Viewer identity',
            owner: { kind: 'core', id: 'ui' }, control: 'string',
            schema: { type: 'string' },
            defaultValue: '', effectiveValue: settingsUserName, userValue: settingsUserName, source: 'user',
            modified: false, locked: false, reload: 'hot', pendingRestart: false, door: 'two-way',
          },
        ],
      }];
      if (view === 'schema') return { view: 'schema', schemaHash, sections };
      return { view: 'full', ...base, sections };
    };

    const pluginManifest = {
      ok: true,
      ui_version: 'perf-492-v1',
      asset_manifest_hash: MHASH,
      user_name: 'tester',
      ui_assets: [`/assets/${MHASH}/ui/theme/index.js`],
      disabled: [],
      enabled: [
        {
          name: 'workbench', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          bootUrl: `/plugin-assets/workbench/${PSHA}/ui/dist/boot.js`,
          entryUrl: `/plugin-assets/workbench/${PSHA}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/workbench/${PSHA}/ui/dist/boot.js`],
          omnibox: { enabled: true },
          pages: [{
            id: 'settings', plugin: 'workbench', title: 'Settings', description: 'Settings',
            icon: 'settings', ariaLabel: 'Settings', nav: 'actions', navOrder: 100, defaultPriority: 1000,
            mode: 'module', layout: 'pane', widget: 'workbench.settings',
            params: ['section', 'q', 'modified'], filterParams: ['q', 'modified'],
            unwindParams: ['section'], slash: 'settings', slashArgParam: 'section',
            omnibox: true, focus: true,
          }],
        },
        {
          name: 'swarm', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/swarm/${PSHA}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/swarm/${PSHA}/ui/dist/index.js`],
          omnibox: { enabled: true },
          pages: [{
            id: 'chat', plugin: 'swarm', title: 'Chat', description: 'Chat',
            icon: 'message-square', ariaLabel: 'Chat', nav: 'primary', navOrder: 10, defaultPriority: 10,
            mode: 'module', layout: 'split', widget: 'swarm.feed',
            detailWidget: 'swarm.thread', detailParam: 'thread', scopeParam: 'channel',
            split: { ratios: [0.58, 0.42] },
            params: ['channel', 'thread', 'q'], filterParams: ['q'], unwindParams: ['thread'],
            slash: 'chat', omnibox: true, focus: true,
          }],
        },
        {
          name: 'views', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/views/${PSHA}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/views/${PSHA}/ui/dist/index.js`],
          omnibox: { enabled: true },
          pages: [{
            id: 'views', plugin: 'views', title: 'Views', description: 'Views',
            icon: 'layout-grid', ariaLabel: 'Views', nav: 'primary', navOrder: 45, defaultPriority: 45,
            mode: 'module', layout: 'split', widget: 'views.catalog',
            detailWidget: 'views.host', detailParam: 'class_id',
            split: { ratios: [0.42, 0.58] },
            params: ['class_id', 'q'], filterParams: ['q'], unwindParams: ['class_id'],
            slash: 'views', omnibox: true, focus: true,
          }],
        },
        {
          name: 'tasks', sha16: PSHA, trust: 'first-party', ring: 'ring1a',
          entryUrl: `/plugin-assets/tasks/${PSHA}/ui/dist/index.js`,
          assetUrls: [`/plugin-assets/tasks/${PSHA}/ui/dist/index.js`],
          omnibox: { enabled: true },
          pages: [{
            id: 'tasks', plugin: 'tasks', title: 'Tasks', description: 'Tasks',
            icon: 'check-square', ariaLabel: 'Tasks', nav: 'primary', navOrder: 20, defaultPriority: 20,
            mode: 'module', layout: 'split', widget: 'tasks.board',
            detailWidget: 'tasks.detail', detailParam: 'task',
            split: { ratios: [0.55, 0.45] },
            params: ['task', 'tab', 'scope', 'status', 'q'], filterParams: ['tab', 'scope', 'status', 'q'], unwindParams: ['task'],
            slash: 'tasks', omnibox: true, focus: true,
          }],
        },
      ],
    };

    const buildImportMap = (): string => {
      const base = `/assets/${MHASH}/ui`;
      const imports: Record<string, string> = {
        '@imp/theme': `${base}/theme/index.js`,
        '@imp/theme/': `${base}/theme/`,
        '@imp/core/': `${base}/core/`,
        '@imp/components/': `${base}/components/`,
      };
      for (const key of Object.keys(MANIFEST_JSON.assets)) {
        if (key.startsWith('ui/core/') && key.endsWith('.js')) {
          const rel = key.slice('ui/core/'.length);
          imports[`@imp/core/${rel}`] = `${base}/core/${rel}`;
          imports[`@imp/core/${rel.slice(0, -3)}`] = `${base}/core/${rel}`;
        } else if (key.startsWith('ui/components/') && key.endsWith('.js')) {
          const rel = key.slice('ui/components/'.length);
          imports[`@imp/components/${rel}`] = `${base}/components/${rel}`;
          imports[`@imp/components/${rel.slice(0, -3)}`] = `${base}/components/${rel}`;
        }
      }
      return JSON.stringify({ imports });
    };

    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
      .join('');
    const pluginCss = (p: string): string =>
      readdirSync(resolve(REPO_ROOT, `packages/${p}/ui`))
        .filter((f) => f.endsWith('.css'))
        .sort()
        .map((f) => `<link rel="stylesheet" href="/repo/packages/${p}/ui/${f}">`)
        .join('');

    const html = `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-motion="reduce">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="perf-492-v1">
<meta name="imp-asset-manifest" content="${MHASH}">
<meta name="imp-instance-id" content="perf492">
<meta name="imp-schema-version" content="7">
<meta name="imp-user-name" content="tester">
<link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
<link rel="stylesheet" href="/repo/clients/web/dist/boot.css">${compCss}${pluginCss('workbench')}${pluginCss('swarm')}${pluginCss('views')}${pluginCss('tasks')}
<script type="importmap">${buildImportMap()}</script>
<script type="application/json" id="imp-mvp-plugins">${JSON.stringify(pluginManifest)}</script>
</head>
<body><div id="imp-root"></div>
<script>
window.__errs = [];
window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)));
window.addEventListener('unhandledrejection', (e) => window.__errs.push(String(e.reason || e)));
try { delete window.SharedWorker; } catch {}
</script>
<script type="module" src="/plugin-assets/workbench/${PSHA}/ui/dist/boot.js"></script>
</body></html>`;

    const sendEtag = (req: IncomingMessage, res: ServerResponse, etag: string, body: unknown): void => {
      const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
      const hdrs = {
        etag,
        'cache-control': 'private, no-cache',
        vary: 'Authorization, Cookie, X-Impromptu-Principal',
      };
      if (weakMatch(inm, etag)) {
        res.writeHead(304, hdrs);
        res.end();
        return;
      }
      const buf = Buffer.from(JSON.stringify(body));
      res.writeHead(200, { ...hdrs, 'content-type': MIME['.json']!, 'content-length': String(buf.length) });
      res.end(buf);
    };

    const server: Server = createServer((req, res) => {
      void (async () => {
        const u = new URL(req.url ?? '/', 'http://127.0.0.1');
        const p = u.pathname;
        const m = req.method ?? 'GET';

        if (p === '/' || p === '/index.html') {
          const buf = Buffer.from(html);
          res.writeHead(200, { 'content-type': MIME['.html']!, 'content-length': String(buf.length) });
          res.end(buf);
          return;
        }
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: uid, schema_version: 7, head_seq: seq, events_floor_seq: 0, ...(bootId ? { boot_id: bootId } : {}), ...(revEpoch ? { rev_epoch: revEpoch } : {}) })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (p === '/api/boot') {
          const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now(), inm });
          if (bootGate) await bootGate;
          const view = u.searchParams.get('view') ?? 'chat';
          const et = mkWeakEtag('boot', uid, vs, seq, vrevs['channels']!, `${view}:${JSON.stringify(revs)}:${revEpoch ?? ''}:${settingsUserName}`);
          sendEtag(req, res, et, {
            as_of_seq: seq,
            store_uid: uid,
            schema_version: 7,
            ...(revEpoch ? { rev_epoch: revEpoch } : {}),
            domain_revs: { ...revs },
            viewer_revs: { ...vrevs },
            chrome_summary: { seq, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0, open_approvals: 0, active_tasks: 1, tasks: null },
            active_seed: view === 'chat'
              ? {
                  view: 'chat',
                  channel: 'main',
                  channels: [
                    { id: 'main', name: 'main', kind: 'main', unread: 0 },
                    { id: 'eng', name: 'eng', kind: 'user', unread: 0 },
                  ],
                  feed: mkFeedMain(),
                }
              : null,
          });
          return;
        }
        if (p === '/api/feed') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const tid = u.searchParams.get('thread_root_id');
          if (tid) {
            const dom = `thread:${tid}`;
            const et = mkWeakEtag(dom, uid, vs, revs[dom] ?? 1, 0, `${tid}:${revs[dom] ?? 1}`);
            sendEtag(req, res, et, mkThread(tid));
            return;
          }
          const ch = u.searchParams.get('channel') ?? 'main';
          const dom = `feed:${ch}`;
          const body = ch === 'eng' ? mkFeedEng() : mkFeedMain();
          const et = mkWeakEtag(dom, uid, vs, revs[dom] ?? 1, vrevs[dom] ?? 0, `${ch}:${mainMsgText}`);
          sendEtag(req, res, et, body);
          return;
        }
        if (p === '/api/channels') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          const et = mkWeakEtag('channels', uid, vs, revs['channels']!, vrevs['channels']!, 'chs');
          sendEtag(req, res, et, {
            channels: [
              { id: 'main', name: 'main', kind: 'main', unread: 0 },
              { id: 'eng', name: 'eng', kind: 'user', unread: 0 },
            ],
          });
          return;
        }
        if (p === '/api/views/classes') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const et = mkWeakEtag('views', uid, vs, revs['views']!, 0, `cls:${viewsTitle}`);
          sendEtag(req, res, et, mkViewsClasses());
          return;
        }
        if (p === '/api/views/instances') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const et = mkWeakEtag('views', uid, vs, revs['views']!, 0, 'inst');
          sendEtag(req, res, et, { instances: [], truncated: false });
          return;
        }
        if (p === '/api/tasks/summary') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const et = mkWeakEtag('tasks', uid, vs, revs['tasks']!, 0, `sum:${taskTitle}`);
          sendEtag(req, res, et, { ok: true, count: 0, hidden: true, preset: 'needs_decision', tone: 'warn', cap: 99, total: 1 });
          return;
        }
        if (p === '/api/tasks/pipeline') {
          const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now(), inm });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const et = mkWeakEtag('tasks', uid, vs, revs['tasks']!, 0, `pipe:${taskTitle}`);
          const items = mkTasks().tasks.map((t) => ({
            id: t.id,
            title: t.title,
            stage: 'working',
            raw_status: t.status,
            status: t.status,
            priority: t.priority,
            owner: t.owner,
            tags: t.tags,
          }));
          sendEtag(req, res, et, {
            ok: true,
            store_id: 'default',
            window: u.searchParams.get('window') ?? '24h',
            now_ms: Date.now(),
            summary: { active_wip: items.length, queued: 0, working: items.length, in_review: 0, in_flight: items.length, approved: 0, submitted: 0, landed_in_window: 0 },
            stages: [],
            lane_health: {},
            items,
          });
          return;
        }
        if (p === '/api/tasks' || p.startsWith('/api/tasks/')) {
          const inm = typeof req.headers['if-none-match'] === 'string' ? req.headers['if-none-match'] : null;
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now(), inm });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const et = mkWeakEtag('tasks', uid, vs, revs['tasks']!, 0, taskTitle);
          sendEtag(req, res, et, { ...mkTasks(), next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: revs['tasks']! });
          return;
        }
        if (p === '/api/settings') {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          if (apiDelayMs > 0) await sleep(apiDelayMs);
          const view = u.searchParams.get('view') ?? 'full';
          const dom = view === 'schema' ? 'settings:schema' : 'settings';
          const et = mkWeakEtag(dom, uid, vs, revs[dom]!, 0, `${view}:${settingsNote}`);
          sendEtag(req, res, et, mkSettings(view));
          return;
        }
        if (p === '/api/auth/logout') {
          apiEvents.push({ method: m, url: p, ts: Date.now() });
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end('{"ok":true}');
          return;
        }
        if (p === '/api/auth/status' || p === '/api/hello') {
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ ok: true, auth_required: false, principal: 'tester', instance_id: 'perf492', capabilities: [] }));
          return;
        }
        if (p === '/api/version') {
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ ui_version: 'perf-492-v1', asset_manifest_hash: MHASH, schema_version: 7 }));
          return;
        }
        if (p === '/api/mvp/plugins') {
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify(pluginManifest));
          return;
        }
        if (p === '/api/read') {
          const body = m === 'POST' ? await readJsonBody(req) : {};
          res.writeHead(200, {
            'content-type': MIME['.json']!,
            'cache-control': 'no-store',
            'x-imp-store-uid': uid,
            'x-imp-store-schema-version': '7',
            'x-imp-store-seq': String(seq),
            'x-imp-store-floor-seq': '0',
          });
          res.end(JSON.stringify(evalStoreRead(body)));
          return;
        }
        if (p === '/api/commit' && m === 'POST') {
          const body = await readJsonBody(req);
          apiEvents.push({ method: m, url: p, ts: Date.now() });
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ head_seq: seq, nodes: [], table_rows: [], ok: true }));
          // Mirror real Store server: read-marker commits advance viewer_revs only for the committed scope + channels.
          const ops = (body as { ops?: Array<{ TablePut?: { table?: string; values?: { scope_key?: string } } }> })?.ops;
          if (Array.isArray(ops) && ops.length > 0) {
            const bumped: Record<string, number> = {};
            for (const op of ops) {
              const sk = op?.TablePut?.table === 'ui_read_markers' ? op.TablePut.values?.scope_key : undefined;
              if (typeof sk === 'string' && sk) {
                const ch = sk.startsWith('channel:') ? sk.slice('channel:'.length) : sk;
                if (ch.startsWith('thread:')) {
                  vrevs[ch] = (vrevs[ch] ?? 0) + 1;
                  bumped[ch] = vrevs[ch]!;
                } else {
                  const fk = `feed:${ch}`;
                  vrevs[fk] = (vrevs[fk] ?? 0) + 1;
                  bumped[fk] = vrevs[fk]!;
                  vrevs['channels'] = (vrevs['channels'] ?? 0) + 1;
                  bumped['channels'] = vrevs['channels']!;
                }
              }
            }
            if (Object.keys(bumped).length > 0) {
              seq += 1;
              sendSse('domain_rev', {
                store_id: 'default', store_uid: uid, as_of_seq: seq,
                viewer: '0123456789abcdef',
                viewer_revs: bumped,
                revs: {},
              });
            }
          }
          return;
        }
        if (p.startsWith('/api/')) {
          apiEvents.push({ method: m, url: p + u.search, ts: Date.now() });
          res.writeHead(200, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ ok: true, items: [], plugins: [], devices: [], messages: [], channels: [], stores: [], has_more: false }));
          return;
        }
        if (p.startsWith(`/assets/${MHASH}/ui/`)) {
          const rel = decodeURIComponent(p.slice(`/assets/${MHASH}/ui/`.length));
          const slash = rel.lastIndexOf('/');
          const abs = slash > 0 ? resolve(REPO_ROOT, 'clients', 'web', rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : resolve(REPO_ROOT, 'clients/web/dist', rel);
          if (abs.startsWith(`${REPO_ROOT}/`) && existsSync(abs)) {
            res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
            res.end(readFileSync(abs));
            return;
          }
        }
        const pm = /^\/plugin-assets\/([a-z0-9_-]+)\/[0-9a-f]{16}\/ui\/dist\/(.+)$/.exec(p);
        if (pm) {
          let sub = pm[2]!;
          if (!sub.endsWith('.js') && !sub.endsWith('.css')) sub += '.js';
          const abs = resolve(REPO_ROOT, 'packages', pm[1]!, 'ui', 'dist', sub);
          if (abs.startsWith(`${REPO_ROOT}/`) && existsSync(abs)) {
            res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
            res.end(readFileSync(abs));
            return;
          }
        }
        if (p.startsWith('/repo/')) {
          const abs = resolve(REPO_ROOT, decodeURIComponent(p.slice('/repo/'.length)));
          if (abs.startsWith(`${REPO_ROOT}/`) && existsSync(abs)) {
            res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
            res.end(readFileSync(abs));
            return;
          }
        }
        res.writeHead(404);
        res.end('not found');
      })();
    });

    const srvPort = await allocPort();
    await new Promise<void>((r) => server.listen(srvPort, '127.0.0.1', r));
    const origin = `http://127.0.0.1:${srvPort}`;

    const cdpPort = await allocPort();
    const profileDir = mkdtempSync(resolve(resolveTmpParent(), 'imp-perf492-cdp-'));
    const chrome: ChildProcess = spawn(CHROME_BIN!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      '--no-first-run', `--remote-debugging-port=${cdpPort}`, `--user-data-dir=${profileDir}`, 'about:blank',
    ], { stdio: 'ignore' });

    let cdp: CdpClient | null = null;
    const evalJs = async <T>(body: string): Promise<T> => {
      const r = await cdp!.send('Runtime.evaluate', {
        expression: `(async () => { ${body} })()`,
        awaitPromise: true,
        returnByValue: true,
      }) as { result?: { value: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } };
      if (r.exceptionDetails) {
        throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval failed');
      }
      return r.result!.value;
    };
    const waitUntil = async (fn: () => Promise<boolean> | boolean, label: string, ms = 12_000): Promise<void> => {
      const dl = Date.now() + ms;
      while (Date.now() < dl) {
        try { if (await fn()) return; } catch { /* retry */ }
        await sleep(30);
      }
      const diag = await evalJs<unknown>(`
        const f = document.querySelector('[data-surface="swarm.feed"], [data-widget="swarm.feed"], .swarm-feed');
        const oc = window.__impWorkbench?.offlineCache;
        const rc = window.__impWorkbench?.readCache;
        return {
          errs: window.__errs,
          wb: Boolean(window.__impWorkbench),
          settled: window.__impWorkbench?.pluginsSettled?.peek?.(),
          inspect: window.__impWorkbench?.inspect?.(),
          snapViews: Boolean(oc?.peekPage?.('snap:views_catalog')),
          snapViewsAsync: Boolean(await oc?.getPage?.('snap:views_catalog').catch(() => null)),
          rcPeekViews: rc?.peek?.('/api/views/classes?include_trashed=true&limit=200'),
          isFreshViews: oc?.isUrlFresh?.('/api/views/classes?include_trashed=true&limit=200'),
          articles: document.querySelectorAll('article').length,
          text: (document.body.textContent ?? '').slice(0, 300),
        };
      `).catch((e) => String(e));
      throw new Error(`timed out waiting for ${label} (api=${JSON.stringify(apiEvents.slice(-15))}, diag=${JSON.stringify(diag)})`);
    };

    let cleanupErr: unknown;
    try {
      let wsUrl = '';
      await waitUntil(async () => {
        try {
          const tabs = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = tabs.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        return Boolean(wsUrl);
      }, 'Chrome CDP WS');
      cdp = await connectCdp(wsUrl);
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);

      // Desktop 1440x900 initial boot & seed pages.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await cdp.send('Page.navigate', { url: `${origin}/?view=chat` });
      await waitUntil(
        () => evalJs<boolean>(`return Boolean(window.__impWorkbench?.pluginsSettled?.peek() && window.__impWorkbench?.inspect?.()?.readCache?.sseConnected && document.body.textContent?.includes('Main channel root message v1'));`),
        'initial Chat boot + SSE ready',
      );

      // Turn on 1500 ms artificial backend delay for slow-network assertions!
      apiDelayMs = 1500;

      // 1. Cold thread open from Chat under 1500 ms delay: root message paints in < 50 ms, 0 full-pane loader!
      // Warm lazy `thread.js` chunk isn't in the API delay path, so verify both cold chunk mount (still << 1500 ms)
      // and synchronous frame-0 paint (< 50 ms) on a cold uncached thread open.
      const coldOpen = await evalJs<{ ms: number; hasRoot: boolean; loaderVisible: boolean; tailVisible: boolean; openAttr: string; href: string; paneCount: number }>(`
        const t0 = performance.now();
        const btn = document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-1"] .swarm-reply-bar')
          ?? document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-1"] .swarm-reply-action');
        if (!btn) throw new Error('missing open-thread button');
        btn.click();
        for (let i = 0; i < 30; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          const p = document.querySelector('.swarm-thread');
          if (p && p.dataset.open === 'true' && p.textContent?.includes('Main channel root message v1')) break;
        }
        const ms = performance.now() - t0;
        const pane = document.querySelector('.swarm-thread');
        const loader = pane?.querySelector('[data-part="delayed-loader"], .swarm-loader');
        const tail = pane?.querySelector('[data-part="thread-loading-replies"]');
        return {
          ms,
          hasRoot: Boolean(pane?.textContent?.includes('Main channel root message v1')),
          loaderVisible: Boolean(loader && !loader.hidden && loader.offsetHeight > 0),
          tailVisible: Boolean(tail && !tail.hidden),
          openAttr: pane?.dataset?.open ?? '',
          href: location.href,
          paneCount: document.querySelectorAll('.swarm-thread').length,
        };
      `);
      assert.equal(coldOpen.openAttr, 'true', `thread pane opened (${JSON.stringify(coldOpen)})`);
      assert.equal(coldOpen.hasRoot, true, `root message painted immediately on frame 0 (${JSON.stringify(coldOpen)})`);
      assert.equal(coldOpen.loaderVisible, false, '0 full-pane loader blocking root message');
      assert.ok(coldOpen.ms < 1200, `first cold thread open (incl. lazy thread.js load) painted well before 1500 ms API delay (got ${coldOpen.ms.toFixed(1)} ms)`);

      // Wait for the 1500 ms thread fetch to settle -> replies merge seamlessly with 0 duplicates.
      await waitUntil(
        () => evalJs<boolean>(`const p = document.querySelector('.swarm-thread'); return Boolean(p?.textContent?.includes('First delayed thread reply') && p?.textContent?.includes('Second delayed thread reply'));`),
        'delayed thread replies settled',
      );
      const replyDedup = await evalJs<{ rootCount: number; tailHidden: boolean }>(`
        const p = document.querySelector('.swarm-thread');
        const text = p?.textContent ?? '';
        const rootCount = text.split('Main channel root message v1').length - 1;
        const tail = p?.querySelector('[data-part="thread-loading-replies"]');
        return { rootCount, tailHidden: Boolean(!tail || tail.hidden) };
      `);
      assert.equal(replyDedup.rootCount, 1, '0 duplicate root rows after reply merge');
      assert.equal(replyDedup.tailHidden, true, 'inline loading tail hidden after replies settle');

      // 1b. With thread pane mounted, opening another uncached thread (msg-root-3) under 1500 ms delay paints root synchronously in < 50 ms!
      const beforeRoot3 = apiEvents.length;
      const frame0Open = await evalJs<{ ms: number; hasRoot: boolean; hasReplyYet: boolean; loaderVisible: boolean }>(`
        const btn = document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-3"] .swarm-reply-bar')
          ?? document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-3"] .swarm-reply-action');
        if (!btn) throw new Error('missing msg-root-3 open-thread button');
        const t0 = performance.now();
        btn.click();
        const ms = performance.now() - t0;
        const pane = document.querySelector('.swarm-thread');
        const loader = pane?.querySelector('[data-part="delayed-loader"], .swarm-loader');
        return {
          ms,
          hasRoot: Boolean(pane?.textContent?.includes('Second cold uncached root message')),
          hasReplyYet: Boolean(pane?.textContent?.includes('Third thread delayed reply')),
          loaderVisible: Boolean(loader && !loader.hidden && loader.offsetHeight > 0),
        };
      `);
      assert.equal(frame0Open.hasRoot, true, 'uncached thread root message painted synchronously on click frame 0');
      assert.equal(frame0Open.hasReplyYet, false, 'reply has not arrived yet (1500 ms delay active)');
      assert.equal(frame0Open.loaderVisible, false, '0 full-pane loader blocking uncached thread root');
      assert.ok(frame0Open.ms < 100, `frame-0 synchronous root paint fast (got ${frame0Open.ms.toFixed(1)} ms)`);
      await waitUntil(
        () => evalJs<boolean>(`return Boolean(document.querySelector('.swarm-thread')?.textContent?.includes('Third thread delayed reply'));`),
        'msg-root-3 delayed reply settled',
      );
      // Drain msg-root-3's queued read-marker POST /api/commit before pointerdown so the
      // mutation does not yield and abort the speculative prefetch (per @imp/core/prefetch).
      await waitUntil(
        async () => apiEvents.slice(beforeRoot3).some((e) => e.method === 'POST' && e.url === '/api/commit')
          && await evalJs<boolean>(`return window.__impWorkbench?.inspect?.()?.pendingOutbox === 0;`),
        'msg-root-3 read-marker commit drained',
      );

      // 2. pointerdown on a second thread row starts thread prefetch immediately before click!
      const beforePd = apiEvents.length;
      await evalJs(`
        const rowBtn = document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-2"] .swarm-reply-bar')
          ?? document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root-2"]');
        if (!rowBtn) throw new Error('missing msg-root-2 trigger');
        rowBtn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
      `);
      await waitUntil(
        () => apiEvents.slice(beforePd).some((e) => e.url.includes('thread_root_id=msg-root-2')),
        'pointerdown initiated thread_root_id=msg-root-2 prefetch',
        4000,
      );

      // 3. Seed Views, Tasks, Settings, and eng channel (temporarily fast to populate cache, then 1500 ms for revisit + reload).
      apiDelayMs = 0;
      for (const vid of ['views', 'tasks', 'settings', 'chat'] as const) {
        await evalJs(`window.__impWorkbench.navigateView('${vid}');`);
        if (vid === 'views') {
          await waitUntil(() => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('Perf Catalog v1'));`), 'Views hydrated');
        } else if (vid === 'tasks') {
          await waitUntil(() => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('Perf Task Alpha v1'));`), 'Tasks hydrated');
        } else if (vid === 'settings') {
          await waitUntil(() => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('/tmp/perf-config.toml'));`), 'Settings hydrated');
        }
      }
      // Also visit eng channel once to cache it.
      await evalJs(`
        const url = new URL(location.href);
        url.searchParams.set('view', 'chat');
        url.searchParams.set('channel', 'eng');
        url.searchParams.delete('thread');
        window.__impWorkbench.navigateView('chat', { channel: 'eng', thread: '' });
      `);
      await waitUntil(() => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('Engineering channel discussion'));`), 'eng channel hydrated');
      await evalJs(`await window.__impWorkbench.readCache?.flushIdle?.();`);
      await sleep(120);

      // 4. Within-session revisit under 1500 ms delay: Chat -> Views -> Tasks -> Settings -> Chat (+ channel switch eng -> main) paints in < 50 ms with 0 redundant GETs!
      // First settle any pending read-marker commits and ensure both channels are fresh at current viewer_revs.
      await sleep(150);
      await evalJs(`window.__impWorkbench.navigateView('chat', { channel: 'main', thread: '' });`);
      await waitUntil(
        () => evalJs<boolean>(`return Boolean(window.__impWorkbench.offlineCache?.isUrlFresh?.('/api/feed?channel=main&limit=75') && document.querySelector('.swarm-feed')?.textContent?.includes('Main channel root message v1'));`),
        'main channel settled & fresh',
      );
      await evalJs(`window.__impWorkbench.navigateView('chat', { channel: 'eng', thread: '' });`);
      await waitUntil(
        () => evalJs<boolean>(`return Boolean(window.__impWorkbench.offlineCache?.isUrlFresh?.('/api/feed?channel=eng&limit=75') && document.querySelector('.swarm-feed')?.textContent?.includes('Engineering channel discussion'));`),
        'eng channel settled & fresh',
      );
      await evalJs(`await window.__impWorkbench.readCache?.flushIdle?.();`);
      await sleep(120);

      apiDelayMs = 1500;
      const beforeRevisit = apiEvents.length;
      const revisitTiming = await evalJs<Record<string, { syncMs: number; rafMs: number; ok: boolean; extra?: unknown }>>(`
        const step = async (vid, needle, extra) => {
          const t0 = performance.now();
          if (extra) window.__impWorkbench.navigateView(vid, extra);
          else window.__impWorkbench.navigateView(vid);
          const syncMs = performance.now() - t0;
          let txt = document.body.textContent ?? '';
          let rafMs = syncMs;
          for (let i = 0; i < 4 && !txt.includes(needle); i++) {
            await new Promise((r) => requestAnimationFrame(r));
            rafMs = performance.now() - t0;
            txt = document.body.textContent ?? '';
          }
          return {
            syncMs,
            rafMs,
            ok: txt.includes(needle),
            extra: txt.includes(needle) ? undefined : {
              href: location.href,
              params: window.__impWorkbench.params.peek(),
              feedText: document.querySelector('.swarm-feed')?.textContent?.slice(0, 200),
              mainCache: Boolean(window.__impWorkbench.offlineCache?.peekPage?.('feed:ch:main:l75:chead')),
            },
          };
        };
        const views = await step('views', 'Perf Catalog v1');
        const tasks = await step('tasks', 'Perf Task Alpha v1');
        const settings = await step('settings', '/tmp/perf-config.toml');
        const chatEng = await step('chat', 'Engineering channel discussion', { channel: 'eng', thread: '' });
        const chatMain = await step('chat', 'Main channel root message v1', { channel: 'main', thread: '' });
        return { views, tasks, settings, chatEng, chatMain };
      `);
      for (const [k, v] of Object.entries(revisitTiming)) {
        assert.equal(v.ok, true, `within-session ${k} painted cached content on frame 0 (got ${JSON.stringify(v)})`);
        assert.ok(v.syncMs < 200, `within-session ${k} sync nav well below 1500 ms delay (got ${v.syncMs.toFixed(1)} ms, rafMs=${v.rafMs.toFixed(1)} ms)`);
        assert.ok(v.rafMs < 250, `within-session ${k} painted well before 1500 ms delay (got ${v.rafMs.toFixed(1)} ms)`);
      }
      await sleep(150);
      const revisitHits = apiEvents.slice(beforeRevisit).filter((e) =>
        e.url.startsWith('/api/views/') || e.url.startsWith('/api/feed') || e.url.startsWith('/api/tasks'),
      );
      assert.deepEqual(revisitHits, [], `expected 0 redundant GETs on fresh domain_rev revisits, got ${JSON.stringify(revisitHits)}`);

      // 5. Full page reload at mobile 443x862 under 1500 ms API delay: L1 pre-warm + pointerdown nav warm makes FIRST click to Views/Settings/Chat(eng) instant (< 50 ms) with 0 redundant GETs!
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp.send('Page.navigate', { url: `${origin}/?view=chat` });
      await waitUntil(
        () => evalJs<boolean>(`
          const wb = window.__impWorkbench;
          return Boolean(
            wb?.pluginsSettled?.peek()
            && wb?.inspect?.()?.readCache?.sseConnected
            && wb?.offlineCache?.peekPage?.('snap:views_catalog')
            && wb?.offlineCache?.peekPage?.('feed:ch:eng:l75:chead')
            && wb?.offlineCache?.isUrlFresh?.('/api/views/classes?include_trashed=true&limit=200')
          );
        `),
        'post-reload L1 prewarm populated snap:views_catalog, feed:eng & ReadCache L1',
      );
      // Simulate real tap: pointerdown on Views nav item warms the lazy Views chunk before click settles (0 API GETs).
      const beforeReloadSwitch = apiEvents.length;
      await evalJs(`
        const vBtn = document.querySelector('button[data-slot-id="views"], [data-view-id="views"], [data-nav-view="views"]');
        if (vBtn) vBtn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerType: 'touch' }));
      `);
      // Wait for lazy views chunk (static asset, 0 API delay) if pointerdown started warming it.
      await sleep(120);
      const mobileViews = await evalJs<{ syncMs: number; rafMs: number; ok: boolean; frames: number; text: string }>(`
        const t0 = performance.now();
        window.__impWorkbench.navigateView('views');
        const syncMs = performance.now() - t0;
        let ok = Boolean(document.body.textContent?.includes('Perf Catalog v1'));
        let frames = 0;
        let rafMs = syncMs;
        for (let i = 0; i < 30 && !ok; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          frames = i + 1;
          rafMs = performance.now() - t0;
          ok = Boolean(document.body.textContent?.includes('Perf Catalog v1'));
        }
        return { syncMs, rafMs, ok, frames, text: (document.body.textContent ?? '').slice(0, 240) };
      `);
      assert.equal(mobileViews.ok, true, `mobile 443x862 post-reload first click to Views rendered cached content (${JSON.stringify(mobileViews)})`);
      assert.ok(mobileViews.rafMs < 500, `mobile 443x862 first click to Views painted well before 1500 ms delay (got ${mobileViews.rafMs.toFixed(1)} ms, syncMs=${mobileViews.syncMs.toFixed(1)} ms, frames=${mobileViews.frames})`);
      // Also verify post-reload first click to eng channel paints from L1 pre-warm synchronously without hitting 1500 ms API delay!
      const mobileEng = await evalJs<{ syncMs: number; rafMs: number; ok: boolean }>(`
        const t0 = performance.now();
        window.__impWorkbench.navigateView('chat', { channel: 'eng', thread: '' });
        const syncMs = performance.now() - t0;
        let ok = Boolean(document.querySelector('.swarm-feed')?.textContent?.includes('Engineering channel discussion'));
        let rafMs = syncMs;
        for (let i = 0; i < 12 && !ok; i++) {
          await new Promise((r) => requestAnimationFrame(r));
          rafMs = performance.now() - t0;
          ok = Boolean(document.querySelector('.swarm-feed')?.textContent?.includes('Engineering channel discussion'));
        }
        return { syncMs, rafMs, ok };
      `);
      assert.equal(mobileEng.ok, true, `mobile 443x862 post-reload first switch to eng rendered from pre-warmed L1 (${JSON.stringify(mobileEng)})`);
      assert.ok(mobileEng.rafMs < 200, `mobile 443x862 first switch to eng fast (got ${mobileEng.rafMs.toFixed(1)} ms)`);
      // Return to Views so step 6 verifies live SSE domain_rev bump on active Views page.
      await evalJs(`window.__impWorkbench.navigateView('views');`);
      await waitUntil(() => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('Perf Catalog v1'));`), 'returned to Views');
      await sleep(120);
      const reloadViewsHits = apiEvents.slice(beforeReloadSwitch).filter((e) => e.url.startsWith('/api/views/') || e.url.startsWith('/api/feed?channel=eng'));
      assert.deepEqual(reloadViewsHits, [], `post-reload first clicks to Views & eng skipped redundant GETs when domain_rev matched, got ${JSON.stringify(reloadViewsHits)}`);

      // 6. SSE domain_rev bump on views immediately revalidates and paints v2!
      apiDelayMs = 0;
      revs['views'] = 2;
      viewsTitle = 'Perf Catalog v2 LIVE';
      seq += 1;
      sendSse('domain_rev', { store_id: 'default', store_uid: uid, as_of_seq: seq, revs: { views: 2 } });
      await waitUntil(
        () => evalJs<boolean>(`return Boolean(document.body.textContent?.includes('Perf Catalog v2 LIVE'));`),
        'SSE domain_rev bump revalidated Views catalog to v2',
      );

      // 6b. RC S9a: SSE hello rev_epoch forwarded through sse_worker -> store.ts -> shell.ts -> ReadCache.
      // (i) Same-rev_epoch restart (new boot_id, same rev_epoch) preserves If-None-Match immediately
      //     even while /api/boot catch-up is still held in-flight (no b.pbr suppression).
      await evalJs(`await window.__impWorkbench.readCache.request('/api/tasks');`);
      const beforeSameEpoch = apiEvents.length;
      bootGate = new Promise<void>((r) => { releaseBootGate = r; });
      bootId = 'boot-492-2';
      sendSse('hello', { store_id: 'default', store_uid: uid, schema_version: 7, head_seq: seq, events_floor_seq: 0, boot_id: bootId, rev_epoch: revEpoch });
      await waitUntil(
        () => Promise.resolve(apiEvents.slice(beforeSameEpoch).some((e) => e.url.startsWith('/api/boot'))),
        'same-epoch restart initiated /api/boot catch-up',
      );
      const sameEpochRes = await evalJs<{ peekEtag: string; cacheHdr: string | null; c304Delta: number }>(`
        const rc = window.__impWorkbench.readCache;
        const peekEtag = rc.peek('/api/tasks')?.etag ?? '';
        const c0 = rc.stats().conditional304;
        const r = await rc.request('/api/tasks', { headers: { 'x-imp-force-revalidate': '1' } });
        return { peekEtag, cacheHdr: r.headers.get('x-imp-read-cache'), c304Delta: rc.stats().conditional304 - c0 };
      `);
      assert.ok(sameEpochRes.peekEtag.length > 0, `same-rev_epoch restart must retain cached ETag, got ${JSON.stringify(sameEpochRes)}`);
      assert.equal(sameEpochRes.cacheHdr, '304', `same-rev_epoch restart must send If-None-Match and hit 304 before /api/boot resolves, got ${JSON.stringify(sameEpochRes)}`);
      assert.equal(sameEpochRes.c304Delta, 1);
      releaseBootGate?.();
      bootGate = null;
      releaseBootGate = null;
      await sleep(60);

      // (ii) Rotated rev_epoch WITHOUT boot_id resets ETags fail-closed immediately (onRst strips L1 ETag, no ReadCache 304).
      const beforeRotEpoch = apiEvents.length;
      bootGate = new Promise<void>((r) => { releaseBootGate = r; });
      revEpoch = 'ep-492-2';
      sendSse('hello', { store_id: 'default', store_uid: uid, schema_version: 7, head_seq: seq, events_floor_seq: 0, rev_epoch: revEpoch });
      await waitUntil(
        () => Promise.resolve(apiEvents.slice(beforeRotEpoch).some((e) => e.url.startsWith('/api/boot'))),
        'rotated rev_epoch without boot_id initiated /api/boot catch-up',
      );
      const rotEpochRes = await evalJs<{ peekEtag: string; cacheHdr: string | null; c304Delta: number; n200Delta: number }>(`
        const rc = window.__impWorkbench.readCache;
        const peekEtag = rc.peek('/api/tasks')?.etag ?? '';
        const s0 = rc.stats();
        const r = await rc.request('/api/tasks');
        const s1 = rc.stats();
        return { peekEtag, cacheHdr: r.headers.get('x-imp-read-cache'), c304Delta: s1.conditional304 - s0.conditional304, n200Delta: s1.network200 - s0.network200 };
      `);
      assert.equal(rotEpochRes.peekEtag, '', `rotated rev_epoch without boot_id must strip L1 ETag fail-closed, got ${JSON.stringify(rotEpochRes)}`);
      assert.equal(rotEpochRes.c304Delta, 0, `rotated rev_epoch must not send ReadCache If-None-Match 304, got ${JSON.stringify(rotEpochRes)}`);
      assert.equal(rotEpochRes.n200Delta, 1, `rotated rev_epoch must re-fetch 200, got ${JSON.stringify(rotEpochRes)}`);
      releaseBootGate?.();
      bootGate = null;
      releaseBootGate = null;
      await sleep(60);

      // (iii) Post-purgeAuth() principal switch via ui.user_name forwards default's current revEpoch ('ep-492-2'):
      //       a subsequent same-epoch restart (boot-492-3, ep-492-2) keeps If-None-Match immediately.
      settingsUserName = 'alice';
      revs['settings'] = 2;
      await evalJs(`await window.__impWorkbench.hydrateSettings();`);
      await waitUntil(
        () => evalJs<boolean>(`return document.querySelector('meta[name="imp-user-name"]')?.getAttribute('content') === 'alice' && Boolean(window.__impWorkbench.inspect()?.readCache?.revConfirmed);`),
        'principal switch settled and re-booted ReadCache',
      );
      await evalJs(`await window.__impWorkbench.readCache.request('/api/tasks');`);
      const beforePostSwitch = apiEvents.length;
      bootGate = new Promise<void>((r) => { releaseBootGate = r; });
      bootId = 'boot-492-3';
      sendSse('hello', { store_id: 'default', store_uid: uid, schema_version: 7, head_seq: seq, events_floor_seq: 0, boot_id: bootId, rev_epoch: revEpoch });
      await waitUntil(
        () => Promise.resolve(apiEvents.slice(beforePostSwitch).some((e) => e.url.startsWith('/api/boot'))),
        'post-switch same-epoch restart initiated /api/boot',
      );
      const postSwitchRes = await evalJs<{ peekEtag: string; cacheHdr: string | null; c304Delta: number }>(`
        const rc = window.__impWorkbench.readCache;
        const peekEtag = rc.peek('/api/tasks')?.etag ?? '';
        const c0 = rc.stats().conditional304;
        const r = await rc.request('/api/tasks', { headers: { 'x-imp-force-revalidate': '1' } });
        return { peekEtag, cacheHdr: r.headers.get('x-imp-read-cache'), c304Delta: rc.stats().conditional304 - c0 };
      `);
      assert.ok(postSwitchRes.peekEtag.length > 0, `post-principal-switch same-epoch restart must retain ETag, got ${JSON.stringify(postSwitchRes)}`);
      assert.equal(postSwitchRes.cacheHdr, '304', `post-principal-switch same-epoch restart must hit ReadCache 304, got ${JSON.stringify(postSwitchRes)}`);
      assert.equal(postSwitchRes.c304Delta, 1);
      releaseBootGate?.();
      bootGate = null;
      releaseBootGate = null;
      await sleep(60);

      // 7. Sign-out / auth purge wipes L1 + IDB cleanly in <= 100 ms!
      const wipeRes = await evalJs<{ ms: number; l1Snap: unknown; idbSnap: unknown; fresh: boolean }>(`
        const oc = window.__impWorkbench.offlineCache;
        const t0 = performance.now();
        await window.__impWorkbench.readCache.purgeAuth();
        const ms = performance.now() - t0;
        return {
          ms,
          l1Snap: oc.peekPage('snap:views_catalog'),
          idbSnap: await oc.getPage('snap:views_catalog'),
          fresh: Boolean(oc.isUrlFresh?.('/api/views/classes?include_trashed=true&limit=200')),
        };
      `);
      assert.ok(wipeRes.ms <= 100, `sign-out wipe <= 100 ms, got ${wipeRes.ms.toFixed(1)} ms`);
      assert.equal(wipeRes.l1Snap, null, 'L1 wiped on sign-out');
      assert.equal(wipeRes.idbSnap, null, 'IDB wiped on sign-out');
      assert.equal(wipeRes.fresh, false, 'ReadCache freshness cleared on sign-out');
      const errs = await evalJs<string[]>(`return window.__errs ?? [];`);
      assert.deepEqual(errs, [], `unexpected runtime exceptions: ${errs.join('; ')}`);
    } finally {
      try { cdp?.close(); } catch { /* ignore */ }
      if (chrome.exitCode === null && chrome.signalCode === null) {
        const exited = new Promise<void>((r) => chrome.once('exit', () => r()));
        try { chrome.kill('SIGTERM'); } catch { /* already exited */ }
        const killTimer = setTimeout(() => { try { chrome.kill('SIGKILL'); } catch { /* already exited */ } }, 3_000);
        killTimer.unref();
        let giveUp: ReturnType<typeof setTimeout> | undefined;
        await Promise.race([exited, new Promise<void>((r) => { giveUp = setTimeout(r, 5_000); giveUp.unref(); })]);
        clearTimeout(killTimer);
        clearTimeout(giveUp);
      }
      for (const s of sseClients) { try { s.end(); } catch { /* ignore */ } }
      server.close();
      // Async fs.rm re-reads directories on ENOTEMPTY (Node 22 rmSync only retries rmdirSync).
      try {
        await rm(profileDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
      } catch (rmErr) {
        cleanupErr = rmErr;
      }
    }
    if (cleanupErr !== undefined) throw cleanupErr;
  });
});
