/**
 * Exhaustive manifest-driven headless Chrome CDP UI surface crawler (Layer 2).
 *
 * Discovers every registered Workbench `[[ui.pages]]` entry directly from OSS
 * `plugin.toml` / `ui/plugin.toml` manifests (zero hardcoded page list), boots
 * the real compiled Workbench shell (`packages/workbench/ui/dist/boot.js`) and
 * every plugin's real `ui/dist/` bundle + stylesheets against a deterministic
 * seeded loopback HTTP server (zero Rust compile required), and walks every
 * registered view and visible `[role="tab"]` subtab across:
 *   - `1440×900` (desktop) & `390×844` (mobile)
 *   - `dark` & `light` color schemes
 *
 * Asserts on every `(view, subtab, viewport, scheme)` cell:
 *   1. `0` console errors
 *   2. `0` uncaught page errors / unhandled rejections
 *   3. `0` HTTP `4xx` / `5xx` responses
 *   4. `0` horizontal overflow (document & active view)
 *   5. `0` floating-omnibox occlusion (`elementsFromPoint` at bottom scrolled item)
 *   6. `0` mid-word tab clipping (unclipped labels, no non-scrollable edge clip,
 *      edge-fade cue when a scrollable tablist straddles a tab, active tab visible)
 *   7. `0` `undefined` / `NaN` / `127.0.0.1` leaks in visible rendered text
 *
 * Skips cleanly ONLY when no Chrome binary exists AND `IMP_REQUIRE_CDP !== '1'`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {createServer as createHttpServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import {type AddressInfo, createServer as createNetServer} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {findChromeBin, resolveTmpParent} from './craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = process.env['IMP_UI_ASSETS_ROOT']?.trim()
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'].trim())
  : resolve(TEST_DIR, '..', '..', '..');
const UI_DIR = resolve(REPO_ROOT, 'clients', 'web');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN = findChromeBin();
const SKIP_CDP =
  !CHROME_BIN && !REQUIRE_CDP
    ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const ASSET_MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as { asset_manifest_hash: string; assets: Record<string, { mime: string }> };
const SHA = /^[0-9a-f]{16}$/.test(ASSET_MANIFEST.asset_manifest_hash)
  ? ASSET_MANIFEST.asset_manifest_hash
  : '0123456789abcdef';
const NOW = 1_700_000_000_000;

interface ViewportSpec {
  readonly name: string;
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
}

function parseViewports(raw: string | undefined): readonly ViewportSpec[] {
  const spec = raw?.trim();
  if (!spec) {
    return [
      { name: '1440x900', width: 1440, height: 900, mobile: false },
      { name: '390x844', width: 390, height: 844, mobile: true },
    ];
  }
  const tokens = spec.split(',').map((s) => s.trim()).filter(Boolean);
  if (tokens.length === 0) {
    throw new Error(`IMP_CRAWLER_VIEWPORTS must not be empty: ${JSON.stringify(raw)}`);
  }
  return tokens.map((tok) => {
    const m = /^(\d{2,5})[xX](\d{2,5})$/.exec(tok);
    if (!m) {
      throw new Error(`invalid IMP_CRAWLER_VIEWPORTS entry ${JSON.stringify(tok)} (expected WxH)`);
    }
    const width = Number(m[1]!);
    const height = Number(m[2]!);
    if (width < 100 || height < 100) {
      throw new Error(`invalid IMP_CRAWLER_VIEWPORTS dimensions ${tok} (expected >= 100px)`);
    }
    return { name: `${width}x${height}`, width, height, mobile: width <= 600 || height <= 500 };
  });
}

function slugPart(raw: string): string {
  return raw.toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64) || 'item';
}

const VIEWPORTS = parseViewports(process.env['IMP_CRAWLER_VIEWPORTS']);
const VISUAL_OUT_DIR =
  process.env['IMP_VISUAL_OUT_DIR']?.trim() || process.env['IMP_SHOTS_DIR']?.trim() || '';

const SCHEMES = ['dark', 'light'] as const;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
};

interface DiscoveredPage {
  readonly id: string;
  readonly plugin: string;
  readonly title: string;
  readonly mode: 'module' | 'frame';
  readonly layout: string;
  readonly nav: string;
  readonly widget?: string;
  readonly frameUrl?: string;
  readonly [k: string]: unknown;
}

interface DiscoveredPlugin {
  readonly name: string;
  readonly pkgDir: string;
  readonly manifestEntry: Record<string, unknown>;
  readonly pages: readonly DiscoveredPage[];
}

function discoverPluginsFromManifests(repoRoot: string, sha: string): DiscoveredPlugin[] {
  const pyBin = process.env['PYTHON3_BIN']?.trim() || 'python3';
  const script = `
import json, pathlib, sys, tomllib

root = pathlib.Path(sys.argv[1]).resolve()
sha = sys.argv[2]

def camel(k: str) -> str:
  parts = k.split('_')
  return parts[0] + ''.join(p[:1].upper() + p[1:] for p in parts[1:])

def camel_deep(v, pbase: str):
  if isinstance(v, list):
    return [camel_deep(x, pbase) for x in v]
  if isinstance(v, dict):
    out = {}
    for k, val in v.items():
      if k == 'spec_ref' and isinstance(val, str):
        out['specUrl'] = f'{pbase}/{val}'
      elif k == 'frame_entry' and isinstance(val, str):
        out['frameUrl'] = f'{pbase}/{val}'
      elif k == 'detail_frame_entry' and isinstance(val, str):
        out['detailFrameUrl'] = f'{pbase}/{val}'
      elif k == 'param_defaults' and isinstance(val, dict):
        out['paramDefaults'] = val
      else:
        out[camel(k)] = camel_deep(val, pbase)
    return out
  return v

cands = []
for top in ('agent', 'packages', 'state'):
  tdir = root / top
  if not tdir.is_dir():
    continue
  dirs = [tdir] if ((tdir / 'plugin.toml').is_file() or (tdir / 'ui' / 'plugin.toml').is_file()) else []
  for ch in sorted(tdir.iterdir()):
    if ch.is_dir() and ch.name not in ('target', 'dist', 'tests', 'node_modules'):
      dirs.append(ch)
  for d in dirs:
    for mf in (d / 'plugin.toml', d / 'ui' / 'plugin.toml'):
      if mf.is_file():
        cands.append((d, mf))

seen = {}
for pkg_dir, mf in cands:
  data = tomllib.loads(mf.read_text(encoding='utf-8'))
  ui = data.get('ui')
  if not isinstance(ui, dict):
    continue
  name = str(data.get('name') or pkg_dir.name)
  if not (ui.get('entry') or ui.get('pages') or ui.get('blocks')):
    continue
  pbase = f'/plugin-assets/{name}/{sha}'
  entry_rel = ui.get('entry')
  styles = [f'{pbase}/{s}' for s in (ui.get('styles') or []) if isinstance(s, str)]
  pages = []
  for pg in ui.get('pages') or []:
    if not isinstance(pg, dict) or not pg.get('id'):
      continue
    out_pg = {'plugin': name, **camel_deep(pg, pbase)}
    out_pg.setdefault('mode', 'module')
    out_pg.setdefault('layout', 'pane')
    out_pg.setdefault('nav', 'none')
    pages.append(out_pg)
  blocks = []
  for blk in ui.get('blocks') or []:
    if not isinstance(blk, dict) or not blk.get('kind'):
      continue
    reps = []
    for r in blk.get('representations') or []:
      if isinstance(r, dict):
        ro = {camel(k): v for k, v in r.items()}
        if isinstance(r.get('entry'), str):
          ro['entryUrl'] = f"{pbase}/{r['entry']}"
        if isinstance(r.get('spec_ref'), str):
          ro['specUrl'] = f"{pbase}/{r['spec_ref']}"
        reps.append(ro)
    bo = {
      'kind': blk['kind'],
      'title': blk.get('title', blk['kind']),
      'description': blk.get('description', ''),
      'representations': reps,
    }
    if isinstance(blk.get('capabilities'), dict):
      bo['capabilities'] = blk['capabilities']
    blocks.append(bo)
  me = {
    'name': name,
    'sha16': sha,
    'trust': 'first-party',
    'ring': 'ring1a',
    'styleUrls': styles,
    'omnibox': {'enabled': True},
    'blocks': blocks,
  }
  if isinstance(entry_rel, str) and (pkg_dir / entry_rel).is_file():
    me['entryUrl'] = f'{pbase}/{entry_rel}'
  if (pkg_dir / 'ui' / 'dist' / 'boot.js').is_file():
    me['bootUrl'] = f'{pbase}/ui/dist/boot.js'
  if pages:
    me['pages'] = pages
  caps = (ui.get('capabilities') or {}).get('capabilities')
  if isinstance(caps, list) and caps:
    me['capabilities'] = caps
  prev = seen.get(name)
  if prev is None or (pages and not prev['pages']):
    seen[name] = {
      'name': name,
      'pkgDir': str(pkg_dir),
      'manifestEntry': me,
      'pages': pages,
    }

print(json.dumps([seen[k] for k in sorted(seen)]))
`;
  const raw = execFileSync(pyBin, ['-c', script, repoRoot, sha], { encoding: 'utf8' });
  return JSON.parse(raw) as DiscoveredPlugin[];
}

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.listen(0, '127.0.0.1', () => {
      const a = s.address() as AddressInfo | null;
      if (!a) { s.close(); rej(new Error('failed to allocate port')); return; }
      s.close((err) => (err ? rej(err) : res(a.port)));
    });
    s.on('error', rej);
  });
}

async function stopProc(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await Promise.race([
    new Promise<void>((r) => proc.once('exit', () => r())),
    new Promise<void>((r) => setTimeout(r, 2_000)),
  ]);
  if (proc.exitCode === null) {
    proc.kill('SIGKILL');
    await Promise.race([
      new Promise<void>((r) => proc.once('exit', () => r())),
      new Promise<void>((r) => setTimeout(r, 1_000)),
    ]);
  }
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  const failAll = (msg: string): void => {
    for (const slot of pending.values()) { clearTimeout(slot.timer); slot.rej(new Error(msg)); }
    pending.clear();
  };
  ws.addEventListener('close', () => failAll('CDP WebSocket closed'));
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const slot = pending.get(m.id);
      if (!slot) return;
      pending.delete(m.id);
      clearTimeout(slot.timer);
      if (m.error) slot.rej(new Error(m.error.message ?? 'CDP error'));
      else slot.res(m.result ?? {});
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => { if (pending.delete(id)) rej(new Error(`CDP timeout on ${method}`)); }, 30_000);
      pending.set(id, { res, rej, timer });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) { set = new Set(); subs.set(method, set); }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => { failAll('CDP closed'); ws.close(); },
  };
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', () => res(''));
  });
}

function buildSeededApiResponse(
  pathname: string,
  method: string,
  body: Record<string, unknown>,
  mvpManifest: Record<string, unknown>,
  frames: Map<string, string>,
): { status: number; contentType?: string; payload: unknown } | null {
  if (pathname === '/api/mvp/plugins') return { status: 200, payload: mvpManifest };
  if (pathname === '/api/version') {
    return {
      status: 200,
      payload: {
        ui_version: 'crawler-v1',
        version: '0.1.0',
        asset_manifest_hash: SHA,
        build_id: 'crawler-v1',
        schema_version: 1,
        min_client_schema_version: 1,
      },
    };
  }
  if (pathname === '/api/hello') {
    return {
      status: 200,
      payload: {
        ok: true,
        capabilities: [],
        auth_required: false,
        principal: 'human:tester',
        user_name: 'tester',
        instance_id: 'crawler-inst',
        store_uid: 'uid-crawler-1',
        role: 'owner',
      },
    };
  }
  if (pathname === '/api/settings') {
    return {
      status: 200,
      payload: {
        file: { path: '/etc/impromptu/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: true,
        unmodeledSections: [],
        sections: [
          {
            id: 'ui',
            title: 'Appearance',
            description: 'Theme and density preferences.',
            fields: [
              {
                path: 'ui.theme',
                label: 'Theme',
                kind: 'enum',
                value: 'default',
                default: 'default',
                options: [
                  { value: 'default', label: 'Default' },
                  { value: 'warm-paper', label: 'Warm Paper' },
                  { value: 'terminal', label: 'Terminal' },
                ],
              },
              {
                path: 'ui.color_scheme',
                label: 'Color scheme',
                kind: 'enum',
                value: 'dark',
                default: 'dark',
                options: [
                  { value: 'dark', label: 'Dark' },
                  { value: 'light', label: 'Light' },
                ],
              },
            ],
          },
        ],
      },
    };
  }
  if (pathname === '/api/frame' && method === 'POST') {
    const cap = randomBytes(16).toString('hex');
    const initNonce = randomBytes(16).toString('hex');
    frames.set(cap, initNonce);
    return { status: 200, payload: { url: `/api/frame/${cap}`, initNonce } };
  }
  const frameM = /^\/api\/frame\/([0-9a-f]{32})$/.exec(pathname);
  if (frameM && frames.has(frameM[1]!)) {
    const nonce = frames.get(frameM[1]!)!;
    const html = `<!doctype html><html><head><meta charset="utf-8"><style>html,body{margin:0;padding:12px;font:13px system-ui,sans-serif;}</style></head><body><main>Computer watch surface ready</main><script>
      window.addEventListener('message', (ev) => {
        const d = ev.data;
        if (d && d.initNonce === ${JSON.stringify(nonce)} && ev.ports && ev.ports[0]) {
          ev.ports[0].postMessage({ type: 'ready', height: 240 });
        }
      });
    </script></body></html>`;
    return { status: 200, contentType: MIME['.html'], payload: html };
  }
  if (pathname === '/api/channels') {
    return {
      status: 200,
      payload: {
        ok: true,
        seq: 10,
        channels: [
          { id: 'main', name: 'main', label: 'main', description: 'Primary channel', unread: 0 },
          { id: 'ops', name: 'ops', label: 'ops', description: 'Operations', unread: 1 },
        ],
      },
    };
  }
  if (pathname === '/api/feed' || pathname === '/api/messages' || pathname === '/api/bootstrap') {
    const messages = Array.from({ length: 18 }, (_, i) => ({
      id: `msg-${i + 1}`,
      thread_id: `msg-${i + 1}`,
      channel: 'main',
      author: i % 2 === 0 ? 'human:tester' : 'agent:lead',
      owner: i % 2 === 0 ? 'human:tester' : 'agent:lead',
      body: `Seeded surface crawler message ${i + 1} verifying layout and bottom scroll clearance.`,
      text: `Seeded surface crawler message ${i + 1} verifying layout and bottom scroll clearance.`,
      created_at: NOW - (18 - i) * 60_000,
      updated_at: NOW - (18 - i) * 60_000,
      seq: i + 1,
      tags: ['message', 'channel:main'],
    }));
    return {
      status: 200,
      payload: { ok: true, seq: 18, head_seq: 18, messages, items: messages, nodes: [], channels: [{ id: 'main', name: 'main', label: 'main' }], has_more: false },
    };
  }
  if (pathname === '/api/brief' || pathname === '/api/waiting') {
    return {
      status: 200,
      payload: {
        ok: true,
        seq: 18,
        decide_count: 0,
        decide: [],
        active: [],
        done: [],
        items: [],
        waiting: [],
      },
    };
  }
  if (pathname === '/api/agents') {
    return {
      status: 200,
      payload: {
        ok: true,
        seq: 18,
        agents: [
          { id: 'lead', name: 'lead', role: 'lead', status: 'idle', model: 'claude/sonnet', updated_at: NOW - 5_000 },
          ...Array.from({ length: 16 }, (_, i) => ({
            id: `worker-${i + 1}`,
            name: `worker-${i + 1}`,
            role: 'worker',
            status: i % 3 === 0 ? 'working' : 'idle',
            model: 'codex/gpt-5',
            updated_at: NOW - (i + 1) * 2_000,
          })),
        ],
        humans: [{ id: 'tester', name: 'tester', role: 'owner' }],
        items: [],
      },
    };
  }
  if (pathname === '/api/agents/sessions' || pathname === '/api/agents/runtimes' || pathname === '/api/agents/interactions' || pathname === '/api/agents/quota') {
    return { status: 200, payload: { ok: true, sessions: [], runtimes: [], interactions: [], items: [], wakes: [], quotas: [], profiles: [] } };
  }
  if (pathname === '/api/boot') {
    return {
      status: 200,
      payload: {
        ok: true,
        store_uid: 'uid-crawler-1',
        schema_version: 1,
        ui_version: 'crawler-v1',
        seq: 18,
        head_seq: 18,
        nodes: [],
        edges: [],
        channels: [{ id: 'main', name: 'main', label: 'main', unread: 0 }],
      },
    };
  }
  if (pathname === '/api/plugins/setup' || pathname === '/api/setup/providers' || pathname === '/api/plugins') {
    return {
      status: 200,
      payload: {
        ok: true,
        plugins: [
          {
            id: 'claude',
            name: 'claude',
            plugin: 'claude',
            display_name: 'Claude',
            enabled: true,
            installed: true,
            ready: true,
            status: 'ready',
            has_setup: true,
            models: [{ id: 'claude/sonnet', label: 'Claude Sonnet', enabled: true, is_default: true }],
          },
        ],
        providers: [],
      },
    };
  }
  if (pathname === '/api/models/catalog' || pathname === '/api/roles/pools') {
    return {
      status: 200,
      payload: { ok: true, default_model: 'claude/sonnet', models: [], providers: [], roles: [], pools: [] },
    };
  }
  if (pathname.startsWith('/api/quota/')) {
    return {
      status: 200,
      payload: {
        ok: true,
        schema_version: 1,
        generated_at_ms: NOW,
        window: '5m',
        models: [],
        endpoints: [],
        slots: [],
        pools: [],
        quota_profiles: [],
        series: [],
        snapshots: [],
      },
    };
  }
  if (pathname === '/api/tasks' || pathname.startsWith('/api/tasks/')) {
    return {
      status: 200,
      payload: {
        ok: true,
        seq: 18,
        tasks: Array.from({ length: 24 }, (_, i) => ({
          id: `task-${i + 1}`,
          title: `Crawler task item ${i + 1}`,
          status: i < 8 ? 'in_progress' : i < 16 ? 'todo' : 'done',
          priority: 2,
          owner: 'worker-1',
          version: 1,
          updated_at: NOW - i * 30_000,
          tags: ['task'],
        })),
        items: [],
        columns: ['todo', 'in_progress', 'in_review', 'done'],
        has_more: false,
      },
    };
  }
  if (pathname === '/api/flywheel/dashboard') {
    return {
      status: 200,
      payload: {
        ok: true,
        seq: 18,
        window: '24h',
        generated_at_ms: NOW,
        summary: { pending_triage_count: 0, active_tasks: 1, landed_count: 3, paused: false },
        sources: [],
        executors: [],
        lanes: [],
        attention: [],
        triage: [],
      },
    };
  }
  if (pathname === '/api/flywheel/health' || pathname === '/api/flywheel/triage') {
    return { status: 200, payload: { ok: true, seq: 18, suites: [], findings: [], items: [], bindings: [], counts: { pending: 0, resolved: 0 } } };
  }
  if (pathname === '/api/diff/changes') {
    return {
      status: 200,
      payload: {
        schema_version: 1,
        providers: [],
        review_providers: [],
        page: {
          items: Array.from({ length: 18 }, (_, i) => ({
            change_ref: `git:HEAD~${i}`,
            title: `Surface crawler change ${i + 1}`,
            state: 'open',
            author: 'tester',
            latest_rev: String(i + 1),
            updated_at_ms: NOW - (i + 1) * 60_000,
            stats: { added: 42 + i, deleted: 3 },
          })),
        },
      },
    };
  }
  if (pathname === '/api/views' || pathname.startsWith('/api/views/')) {
    return { status: 200, payload: { ok: true, seq: 18, views: [], classes: [], instances: [], items: [] } };
  }
  if (pathname === '/api/v1/query') {
    return { status: 200, payload: { ok: true, seq: 18, head_seq: 18, result: { items: [], exhausted: true } } };
  }
  if (pathname === '/api/v1/read') {
    const rd = (body['read'] as Record<string, unknown> | undefined) ?? {};
    if ('Snapshot' in rd) {
      const reads = ((rd['Snapshot'] as { reads?: unknown[] } | undefined)?.reads) ?? [];
      return { status: 200, payload: { result: { Snapshot: { seq: 18, results: reads.map(() => ({ Nodes: [], Edges: [], Node: null })) } } } };
    }
    return { status: 200, payload: { result: { Node: null, Nodes: [], Edges: [], TableRows: [] } } };
  }
  if (pathname === '/api/v1/table_revs') return { status: 200, payload: { revs: {} } };
  if (pathname === '/api/read' || pathname === '/api/state' || pathname === '/api/query') {
    return { status: 200, payload: { ok: true, seq: 18, results: [], nodes: [], edges: [], items: [], result: { Node: null, Nodes: [], items: [], exhausted: true } } };
  }
  if (pathname === '/api/stores' || pathname === '/api/spaces' || pathname === '/api/devices' || pathname === '/api/approvals' || pathname === '/api/attachments/sources' || pathname === '/api/attachments/recent' || pathname === '/api/auth/devices' || pathname === '/api/tailscale/status' || pathname === '/api/update/status' || pathname === '/api/upgrade/status' || pathname === '/api/chrome/summary' || pathname === '/api/notifications' || pathname === '/api/secrets' || pathname === '/api/plugins/secrets') {
    return { status: 200, payload: { ok: true, seq: 18, stores: [], spaces: [], devices: [], approvals: [], sources: [], items: [], secrets: [], enabled: false, up_to_date: true } };
  }
  return null;
}

interface CellAudit {
  readonly docOverflowPx: number;
  readonly viewOverflowPx: number;
  readonly viewRightBleedPx: number;
  readonly occlusions: readonly string[];
  readonly scrollersChecked: number;
  readonly clippedTabs: readonly string[];
  readonly textLeaks: readonly string[];
}

interface CellReport {
  readonly view: string;
  readonly subtab: string;
  readonly viewport: string;
  readonly theme: string;
  readonly passed: boolean;
  readonly geometry: CellAudit | null;
  readonly console_errors: readonly string[];
  readonly page_errors: readonly string[];
  readonly http_errors: readonly string[];
  readonly failures: readonly string[];
  readonly screenshot: string | null;
}

describe('exhaustive CDP UI surface crawler (Layer 2)', { skip: SKIP_CDP }, () => {
  let plugins: DiscoveredPlugin[] = [];
  let pages: DiscoveredPage[] = [];
  let httpSrv: Server | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp | null = null;
  let userDir = '';
  let origin = '';
  const sseClients = new Set<ServerResponse>();
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const httpErrors: string[] = [];
  const unmappedApis = new Set<string>();

  const ev = async <T>(body: string): Promise<T> => {
    assert.ok(cdp, 'CDP client not connected');
    const out = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'CDP eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) {
        if (${expr}) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  before(async () => {
    assert.ok(CHROME_BIN, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    plugins = discoverPluginsFromManifests(REPO_ROOT, SHA);
    pages = plugins.flatMap((p) => p.pages).sort((a, b) => a.id.localeCompare(b.id));
    assert.ok(pages.length >= 13, `expected >= 13 registered plugin pages, discovered ${pages.length}`);

    const pluginByName = new Map(plugins.map((p) => [p.name, p]));
    const mvpManifest = {
      ok: true,
      ui_version: 'crawler-v1',
      asset_manifest_hash: SHA,
      user_name: 'tester',
      viewer_principal: 'human:tester',
      auth_required: false,
      feedback_destination: true,
      disabled: [],
      enabled: plugins.map((p) => p.manifestEntry),
    };

    const compCss = readdirSync(join(UI_DIR, 'components'))
      .filter((f) => f.endsWith('.css'))
      .sort();
    const wbCss = ['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'];
    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/theme/': `/assets/${SHA}/ui/theme/`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };
    const renderHtml = (): string => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" style="color-scheme: dark;">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-ui-build-id" content="crawler-v1">
  <meta name="imp-asset-manifest" content="${SHA}">
  <meta name="imp-instance-id" content="crawler-inst">
  <meta name="imp-user-name" content="tester">
  <meta name="imp-viewer-principal" content="human:tester">
  <meta name="imp-feedback-enabled" content="1">
  <title>Impromptu Surface Crawler</title>
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/boot.css">
  ${compCss.map((c) => `<link rel="stylesheet" href="/assets/${SHA}/ui/components/${c}">`).join('\n  ')}
  ${wbCss.map((c) => `<link rel="stylesheet" href="/plugin-assets/workbench/${SHA}/ui/${c}.css">`).join('\n  ')}
  <script type="importmap">${JSON.stringify(importMap).replace(/</g, '\\u003c')}</script>
  <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(mvpManifest).replace(/</g, '\\u003c')}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body>
</html>`;

    const frames = new Map<string, string>();
    const port = await allocPort();
    origin = `http://127.0.0.1:${port}`;
    httpSrv = createHttpServer((req, res) => {
      void (async () => {
        const u = new URL(req.url ?? '/', origin);
        const p = u.pathname;
        const method = (req.method ?? 'GET').toUpperCase();
        // Capture worker/SharedWorker 4xx/5xx responses invisible to page-target CDP Network events.
        res.on('finish', () => {
          if (res.statusCode >= 400) {
            const entry = `${res.statusCode} ${method} ${p}`;
            if (!httpErrors.includes(entry)) httpErrors.push(entry);
          }
        });
        if (p === '/' || p === '/index.html') {
          res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
          res.end(renderHtml());
          return;
        }
        if (p === '/favicon.ico') { res.writeHead(204); res.end(); return; }
        if (p === '/sw.js') {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end('// no-op service worker for deterministic surface crawler\n');
          return;
        }
        if (p === '/config.json') {
          res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
          res.end(JSON.stringify({ stores: [] }));
          return;
        }
        if (p === '/api/events') {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive' });
          res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 'uid-crawler-1', seq: 18, schema_version: 1, ui_version: 'crawler-v1' })}\n\n`);
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (p.startsWith('/api/')) {
          const rawBody = method === 'GET' || method === 'HEAD' ? '' : await readBody(req);
          let parsed: Record<string, unknown> = {};
          if (rawBody) {
            try { parsed = JSON.parse(rawBody) as Record<string, unknown>; } catch { parsed = {}; }
          }
          const hit = buildSeededApiResponse(p, method, parsed, mvpManifest, frames);
          if (hit) {
            res.writeHead(hit.status, {
              'content-type': hit.contentType ?? MIME['.json']!,
              'cache-control': 'no-store',
              'x-imp-store-seq': '18',
            });
            res.end(typeof hit.payload === 'string' ? hit.payload : JSON.stringify(hit.payload));
            return;
          }
          unmappedApis.add(`${method} ${p}`);
          res.writeHead(404, { 'content-type': MIME['.json']! });
          res.end(JSON.stringify({ error: `unmapped API ${method} ${p}` }));
          return;
        }
        if (p === `/assets/${SHA}/ui/theme.css` || p === `/assets/${SHA}/ui/boot.css` || p === `/assets/${SHA}/ui/boot.js`) {
          const fp = join(UI_DIR, 'dist', p.slice(`/assets/${SHA}/ui/`.length));
          if (existsSync(fp)) {
            res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
            res.end(readFileSync(fp));
            return;
          }
        }
        const uiM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components|shell)/(.+)$`).exec(p);
        if (uiM && !uiM[2]!.includes('..')) {
          const dir = uiM[1]!;
          let sub = uiM[2]!;
          if (sub.endsWith('.css')) {
            const fp = resolve(UI_DIR, dir, sub);
            if (fp.startsWith(`${UI_DIR}/`) && existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME['.css']! });
              res.end(readFileSync(fp));
              return;
            }
          } else {
            if (!sub.endsWith('.js')) sub += '.js';
            const slash = sub.lastIndexOf('/');
            const cands = [
              resolve(UI_DIR, dir, 'dist', sub),
              ...(slash >= 0 ? [resolve(UI_DIR, dir, sub.slice(0, slash), 'dist', sub.slice(slash + 1))] : []),
            ];
            const fp = cands.find((c) => c.startsWith(`${UI_DIR}/`) && existsSync(c));
            if (fp) {
              res.writeHead(200, { 'content-type': MIME['.js']! });
              res.end(readFileSync(fp));
              return;
            }
          }
        }
        const plugM = /^\/plugin-assets\/([a-z0-9_-]+)\/[0-9a-f]{16}\/(ui\/.+)$/.exec(p);
        if (plugM && !plugM[2]!.includes('..')) {
          const plug = pluginByName.get(plugM[1]!);
          if (plug) {
            let rel = plugM[2]!;
            let fp = resolve(plug.pkgDir, rel);
            if (!existsSync(fp) && !extname(rel)) {
              rel += '.js';
              fp = resolve(plug.pkgDir, rel);
            }
            if (fp.startsWith(`${plug.pkgDir}/`) && existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
              res.end(readFileSync(fp));
              return;
            }
          }
        }
        res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
        res.end(`not found: ${p}`);
      })().catch((err: unknown) => {
        if (!res.headersSent) {
          res.writeHead(500, { 'content-type': 'text/plain; charset=utf-8' });
        }
        if (!res.writableEnded) res.end(String(err));
      });
    });
    await new Promise<void>((res) => httpSrv!.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    userDir = mkdtempSync(join(resolveTmpParent(), 'imp-surface-crawler-'));
    chr = spawn(
      CHROME_BIN,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${cPort}`,
        `--user-data-dir=${userDir}`,
        'about:blank',
      ],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline && !wsUrl) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch {
        // Wait for Chrome CDP listener.
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'timed out waiting for Chrome DevTools WebSocket');
    cdp = await openCdp(wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    cdp.on('Runtime.consoleAPICalled', (params) => {
      if (params['type'] === 'error') {
        const args = (params['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
      }
    });
    cdp.on('Runtime.exceptionThrown', (params) => {
      const det = params['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(det?.exception?.description ?? det?.text ?? JSON.stringify(params));
    });
    cdp.on('Network.responseReceived', (params) => {
      const resp = params['response'] as { url?: string; status?: number } | undefined;
      if (resp && typeof resp.status === 'number' && resp.status >= 400) {
        httpErrors.push(`${resp.status} ${resp.url ?? ''}`);
      }
    });

    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await waitFor('Boolean(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)', 'Workbench boot', 15_000);
    // Seed an unsent draft so the drafts view renders populated content.
    await ev(`
      const wb = window.__impWorkbench;
      wb.drafts?.set?.('omni:crawler-draft', {
        text: 'Unsent surface crawler draft',
        attachments: [],
        selectionStart: 0,
        selectionEnd: 0,
        updatedMs: ${NOW},
        origin: { view: wb.view.peek(), params: {} },
      });
    `);
  });

  after(async () => {
    try {
      cdp?.close();
      await stopProc(chr);
      for (const s of sseClients) { try { s.end(); } catch { /* ignore */ } }
      sseClients.clear();
      if (httpSrv) {
        const srv = httpSrv;
        srv.closeAllConnections?.();
        await new Promise<void>((res) => srv.close(() => res()));
      }
    } finally {
      if (userDir) rmSync(userDir, { recursive: true, force: true });
    }
  });

  it(`walks every registered view & subtab across ${VIEWPORTS.map((v) => v.name).join(' & ')} x dark & light with zero defects`, async () => {
    const runtimeIds = await ev<string[]>('return window.__impWorkbench.pages.peek().map((p) => p.id).sort();');
    const manifestIds = pages.map((p) => p.id).sort();
    assert.deepEqual(runtimeIds, manifestIds, 'runtime wb.pages must match every discovered plugin.toml [[ui.pages]] entry');

    if (VISUAL_OUT_DIR) mkdirSync(VISUAL_OUT_DIR, { recursive: true });
    const capturePng = async (filename: string): Promise<string | null> => {
      if (!VISUAL_OUT_DIR || !cdp) return null;
      try {
        const res = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
        const data = typeof res['data'] === 'string' ? res['data'] : '';
        if (!data) return null;
        writeFileSync(join(VISUAL_OUT_DIR, filename), Buffer.from(data, 'base64'));
        return filename;
      } catch {
        return null;
      }
    };

    const failures: string[] = [];
    const cellReports: CellReport[] = [];
    let cellsChecked = 0;
    let totalScrollersChecked = 0;
    const walkedViews = new Set<string>();

    for (const vp of VIEWPORTS) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: 1,
        mobile: vp.mobile,
      });
      for (const scheme of SCHEMES) {
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: scheme }],
        });
        await ev(`
          const themeMod = await import('@imp/theme');
          themeMod.setTheme({ theme: 'default', scheme: ${JSON.stringify(scheme)}, contrast: 'normal' }, { persist: false });
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);

        for (const pg of pages) {
          const viewConsoleStart = consoleErrors.length;
          const viewPageStart = pageErrors.length;
          const viewHttpStart = httpErrors.length;
          await ev(`
            const wb = window.__impWorkbench;
            wb.closeDetail?.();
            wb.navigateView(${JSON.stringify(pg.id)});
          `);
          try {
            await waitFor(
              `(() => {
                const wb = window.__impWorkbench;
                if (!wb || wb.view.peek() !== ${JSON.stringify(pg.id)}) return false;
                const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
                if (!root || root.hidden) return false;
                if (${JSON.stringify(pg.mode)} === 'frame') {
                  return Boolean(root.querySelector('imp-frame, iframe, imp-state-card'));
                }
                const slot = root.querySelector('[data-widget-slot]');
                return Boolean(slot && slot.childElementCount > 0);
              })()`,
              `mount view ${pg.id} (${vp.name}/${scheme})`,
              8_000,
            );
          } catch (err) {
            const msg = `[${vp.name}/${scheme}/${pg.id}] mount failed: ${err instanceof Error ? err.message : String(err)}`;
            failures.push(msg);
            const shot = await capturePng(`FAIL__${vp.name}__${scheme}__${slugPart(pg.id)}__mount.png`);
            cellReports.push({
              view: pg.id,
              subtab: 'mount',
              viewport: vp.name,
              theme: scheme,
              passed: false,
              geometry: null,
              console_errors: consoleErrors.slice(viewConsoleStart),
              page_errors: pageErrors.slice(viewPageStart),
              http_errors: httpErrors.slice(viewHttpStart),
              failures: [msg],
              screenshot: shot,
            });
            continue;
          }
          await ev(`
            await new Promise((r) => setTimeout(r, 80));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          `);
          walkedViews.add(pg.id);

          // Discover visible, enabled [role="tab"] subtabs inside the active view.
          const subtabs = await ev<Array<{ index: number; label: string }>>(`
            const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
            if (!root) return [];
            const tabs = [...root.querySelectorAll('[role="tab"]')];
            const out = [];
            tabs.forEach((t, i) => {
              if (t.hasAttribute('disabled') || t.getAttribute('aria-disabled') === 'true') return;
              const r = t.getBoundingClientRect();
              const cs = getComputedStyle(t);
              if (r.width <= 0 || r.height <= 0 || cs.display === 'none' || cs.visibility === 'hidden') return;
              const label = (t.textContent || t.getAttribute('aria-label') || 'tab-' + i).trim().replace(/\\s+/g, ' ');
              out.push({ index: i, label });
            });
            return out;
          `);

          const steps: Array<{ index: number | null; label: string }> = [
            { index: null, label: 'default' },
            ...subtabs.slice(0, 12),
          ];

          for (const step of steps) {
            const cellConsoleStart = step.index === null ? viewConsoleStart : consoleErrors.length;
            const cellPageStart = step.index === null ? viewPageStart : pageErrors.length;
            const cellHttpStart = step.index === null ? viewHttpStart : httpErrors.length;
            if (step.index !== null) {
              const clicked = await ev<boolean>(`
                const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
                const t = root?.querySelectorAll('[role="tab"]')[${step.index}];
                if (!t || t.getAttribute('aria-selected') === 'true') return false;
                t.scrollIntoView({ block: 'nearest', inline: 'nearest' });
                t.click();
                await new Promise((r) => setTimeout(r, 50));
                await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                return true;
              `);
              if (!clicked) continue;
            }

            cellsChecked += 1;
            const audit = await ev<CellAudit>(`
              const vw = window.innerWidth;
              const vh = window.innerHeight;
              const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
              const isVis = (el) => {
                if (!el || el.hidden) return false;
                const cs = getComputedStyle(el);
                if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false;
                const r = el.getBoundingClientRect();
                return r.width > 0 && r.height > 0;
              };

              const docOverflowPx = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
              const vr = root.getBoundingClientRect();
              const viewRightBleedPx = Math.max(0, Math.round(vr.right - vw));
              const viewOverflowPx = Math.max(0, root.scrollWidth - root.clientWidth);

              // 1. Floating-omnibox occlusion check via elementsFromPoint at bottom scrolled item.
              const occlusions = [];
              let scrollersChecked = 0;
              const omniRoot = document.querySelector('.imp-wb-omnibox');
              const omniBar =
                document.querySelector('.imp-wb-omnibox imp-omnibox [data-part="bar"]')
                ?? document.querySelector('.imp-wb-omnibox imp-omnibox')
                ?? omniRoot;
              if (omniBar && omniRoot && isVis(omniBar) && !document.querySelector('[data-omnibox-docked]')) {
                const or = omniBar.getBoundingClientRect();
                const scrollers = [root, ...root.querySelectorAll('*')].filter((el) => {
                  if (!isVis(el)) return false;
                  const cs = getComputedStyle(el);
                  return (cs.overflowY === 'auto' || cs.overflowY === 'scroll') && el.scrollHeight > el.clientHeight + 2;
                });
                scrollersChecked = scrollers.length;
                for (const sc of scrollers) {
                  const prevTop = sc.scrollTop;
                  sc.scrollTop = sc.scrollHeight;
                  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                  let bottomEl = null;
                  let bottomY = -Infinity;
                  let bottomOverlapEl = null;
                  let bottomOverlapY = -Infinity;
                  const scRect = sc.getBoundingClientRect();
                  for (const el of sc.querySelectorAll('*')) {
                    if (!isVis(el) || el.tagName === 'SVG' || el.closest('svg')) continue;
                    const cs = getComputedStyle(el);
                    if (cs.position === 'sticky' || cs.position === 'fixed') continue;
                    const hasDirectText = [...el.childNodes].some((n) => n.nodeType === 3 && (n.nodeValue || '').trim().length > 0);
                    const isCtrl = el.matches('button, a, input, textarea, imp-button, imp-badge, imp-chip, imp-meter');
                    if (!hasDirectText && !isCtrl) continue;
                    const r = el.getBoundingClientRect();
                    if (r.bottom > scRect.bottom + 2 || r.top < scRect.top - 2) continue;
                    if (r.bottom > bottomY) { bottomY = r.bottom; bottomEl = el; }
                    if (Math.min(r.right, or.right) > Math.max(r.left, or.left) + 2 && r.bottom > bottomOverlapY) {
                      bottomOverlapY = r.bottom;
                      bottomOverlapEl = el;
                    }
                  }
                  bottomEl = bottomOverlapEl ?? bottomEl;
                  if (bottomEl) {
                    const br = bottomEl.getBoundingClientRect();
                    const ovL = Math.max(br.left, or.left);
                    const ovR = Math.min(br.right, or.right);
                    const sampleX = ovR > ovL + 2 ? (ovL + ovR) / 2 : (br.left + br.right) / 2;
                    const sampleY = Math.min(vh - 2, Math.max(2, br.bottom - Math.min(4, br.height / 2)));
                    if (sampleX >= 0 && sampleX < vw && sampleY >= 0 && sampleY < vh) {
                      const stack = document.elementsFromPoint(sampleX, sampleY);
                      const omniIdx = stack.findIndex((n) => omniRoot.contains(n) && getComputedStyle(n).pointerEvents !== 'none');
                      const itemIdx = stack.findIndex((n) => n === bottomEl || bottomEl.contains(n));
                      if (omniIdx >= 0 && (itemIdx < 0 || omniIdx < itemIdx)) {
                        const snippet = (bottomEl.textContent || bottomEl.tagName).trim().slice(0, 40);
                        occlusions.push(bottomEl.tagName.toLowerCase() + ' "' + snippet + '" at (' + Math.round(sampleX) + ',' + Math.round(sampleY) + ') occluded by omnibox (bottom=' + Math.round(br.bottom) + ', omniTop=' + Math.round(or.top) + ')');
                      }
                    }
                  }
                  sc.scrollTop = prevTop;
                }
              }

              // 2. Mid-word tab clipping check.
              const clippedTabs = [];
              const hasFadeCue = (el) => {
                let cur = el;
                for (let d = 0; d < 2 && cur; d++, cur = cur.parentElement) {
                  const cs = getComputedStyle(cur);
                  const mask = cs.maskImage || cs.webkitMaskImage || 'none';
                  if (mask && mask !== 'none') return true;
                  for (const pseudo of ['::before', '::after']) {
                    const pcs = getComputedStyle(cur, pseudo);
                    if (pcs.content !== 'none' && pcs.backgroundImage.includes('gradient')) return true;
                  }
                }
                return false;
              };
              for (const tab of root.querySelectorAll('[role="tab"]')) {
                if (!isVis(tab)) continue;
                const label = (tab.textContent || '').trim().replace(/\\s+/g, ' ');
                const tcs = getComputedStyle(tab);
                if (tcs.overflowX !== 'visible' && tcs.textOverflow !== 'ellipsis' && tab.scrollWidth > tab.clientWidth + 2) {
                  clippedTabs.push('tab "' + label + '" self-clipped (' + tab.scrollWidth + '>' + tab.clientWidth + ')');
                }
                const list = tab.closest('[role="tablist"]');
                if (!list || !isVis(list)) continue;
                const lcs = getComputedStyle(list);
                const lr = list.getBoundingClientRect();
                const tr = tab.getBoundingClientRect();
                const straddlesRight = tr.left < lr.right - 2 && tr.right > lr.right + 2;
                const straddlesLeft = tr.right > lr.left + 2 && tr.left < lr.left - 2;
                if (lcs.overflowX === 'hidden' || lcs.overflowX === 'clip') {
                  if (tr.right > lr.right + 2 || tr.left < lr.left - 2) {
                    clippedTabs.push('tab "' + label + '" clipped by non-scrollable tablist');
                  }
                } else if (lcs.overflowX === 'auto' || lcs.overflowX === 'scroll') {
                  if (tab.getAttribute('aria-selected') === 'true' && (tr.right > lr.right + 2 || tr.left < lr.left - 2)) {
                    clippedTabs.push('active tab "' + label + '" clipped or scrolled outside tablist edge');
                  } else if ((straddlesRight || straddlesLeft) && !hasFadeCue(list)) {
                    clippedTabs.push('tab "' + label + '" straddles scrollable tablist edge without fade cue');
                  }
                }
              }

              // 3. Visible text leaks (undefined / NaN / 127.0.0.1).
              const textLeaks = [];
              const leakRe = /\\b(?:undefined|NaN|127\\.0\\.0\\.1)\\b/;
              const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
              let node;
              while ((node = walker.nextNode())) {
                const txt = (node.nodeValue || '').trim();
                if (!txt || !leakRe.test(txt)) continue;
                const p = node.parentElement;
                if (!p || /^(?:SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(p.tagName)) continue;
                if (p.closest('[hidden], [aria-hidden="true"]')) continue;
                if (!isVis(p)) continue;
                textLeaks.push(p.tagName.toLowerCase() + ': "' + txt.slice(0, 80) + '"');
              }

              return { docOverflowPx, viewOverflowPx, viewRightBleedPx, occlusions, scrollersChecked, clippedTabs, textLeaks };
            `);

            totalScrollersChecked += audit.scrollersChecked;
            const tag = `[${vp.name}/${scheme}/${pg.id}#${step.label}]`;
            const cellFailures: string[] = [];
            if (audit.docOverflowPx > 1) cellFailures.push(`${tag} doc horizontal overflow: ${audit.docOverflowPx}px`);
            if (audit.viewRightBleedPx > 1) cellFailures.push(`${tag} view right bleed: ${audit.viewRightBleedPx}px`);
            if (audit.viewOverflowPx > 1) cellFailures.push(`${tag} view horizontal overflow: ${audit.viewOverflowPx}px`);
            for (const o of audit.occlusions) cellFailures.push(`${tag} occlusion: ${o}`);
            for (const c of audit.clippedTabs) cellFailures.push(`${tag} tab-clip: ${c}`);
            for (const l of audit.textLeaks) cellFailures.push(`${tag} text-leak: ${l}`);
            failures.push(...cellFailures);

            const cellConsole = consoleErrors.slice(cellConsoleStart);
            const cellPage = pageErrors.slice(cellPageStart);
            const cellHttp = httpErrors.slice(cellHttpStart);
            const cellPassed =
              cellFailures.length === 0 &&
              cellConsole.length === 0 &&
              cellPage.length === 0 &&
              cellHttp.length === 0;
            let shot: string | null = null;
            if (!cellPassed) {
              shot = await capturePng(
                `FAIL__${vp.name}__${scheme}__${slugPart(pg.id)}__${slugPart(step.label)}.png`,
              );
            } else if (step.index === null) {
              shot = await capturePng(`${vp.name}__${scheme}__${slugPart(pg.id)}.png`);
            }
            cellReports.push({
              view: pg.id,
              subtab: step.label,
              viewport: vp.name,
              theme: scheme,
              passed: cellPassed,
              geometry: audit,
              console_errors: cellConsole,
              page_errors: cellPage,
              http_errors: cellHttp,
              failures: cellFailures,
              screenshot: shot,
            });
          }
        }
      }
    }

    if (VISUAL_OUT_DIR) {
      writeFileSync(
        join(VISUAL_OUT_DIR, 'surface-crawler-report.json'),
        JSON.stringify(
          {
            schema_version: 1,
            viewports: VIEWPORTS,
            schemes: SCHEMES,
            views_total: pages.length,
            views_walked: walkedViews.size,
            cells_checked: cellsChecked,
            scrollers_checked: totalScrollersChecked,
            unmapped_apis: [...unmappedApis].sort(),
            console_errors: consoleErrors,
            page_errors: pageErrors,
            http_errors: httpErrors,
            failures,
            cells: cellReports,
          },
          null,
          2,
        ) + '\n',
      );
    }

    const summary = [
      `walked ${walkedViews.size}/${pages.length} views (${cellsChecked} view/subtab/viewport/scheme cells, ${totalScrollersChecked} scrollable panes probed)`,
      ...(unmappedApis.size ? [`unmapped APIs: ${[...unmappedApis].sort().join(', ')}`] : []),
      ...(httpErrors.length ? [`HTTP 4xx/5xx (${httpErrors.length}):\n  ${httpErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(consoleErrors.length ? [`console errors (${consoleErrors.length}):\n  ${consoleErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(pageErrors.length ? [`page errors (${pageErrors.length}):\n  ${pageErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(failures.length ? [`layout/surface failures (${failures.length}):\n  ${failures.slice(0, 60).join('\n  ')}`] : []),
    ].join('\n');

    assert.equal(walkedViews.size, pages.length, summary);
    assert.equal(httpErrors.length, 0, summary);
    assert.equal(consoleErrors.length, 0, summary);
    assert.equal(pageErrors.length, 0, summary);
    assert.equal(failures.length, 0, summary);
    assert.ok(cellsChecked >= pages.length * VIEWPORTS.length * SCHEMES.length, summary);
    assert.ok(totalScrollersChecked > 0, `expected >= 1 scrollable pane probed; ${summary}`);
    console.log(`[surface-crawler] ${summary}`);
  });
});
