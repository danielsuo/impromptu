/**
 * Two-session mobile (375x812) <-> desktop (1440x900) live cross-session SSE sync CDP suite (task-9).
 *
 * Launches two completely isolated Chrome BrowserContexts (zero shared SharedWorker,
 * BroadcastChannel, IndexedDB, cookies, or localStorage) against one shared HTTP + SSE Store
 * server speaking the real `clients/web/core/transports/store.ts` + `sse_worker.ts` wire protocol,
 * mounting the real compiled `workbench.shell` (`connectEvents: true, loadPlugins: true`) and
 * `packages/swarm/ui/dist/*` (`swarm.feed`, `swarm.thread`, `swarm.agents`, `swarm.omnibox.store`).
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
import {
  createServer,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from 'node:http';
import type {AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';
import {stopChromeAndCleanProfile} from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const SWARM_DIR = resolve(SWARM_UI_DIR, '..');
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

const PLUGIN_TOML = readFileSync(join(SWARM_DIR, 'plugin.toml'), 'utf8');
const OMNIBOX_NODE_TAGS = (() => {
  const m = /^node_tags\s*=\s*(\[[^\]]+\])/m.exec(PLUGIN_TOML);
  return m?.[1]
    ? (JSON.parse(m[1]) as string[])
    : ['channel', 'message', 'task', 'goal', 'agent'];
})();

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

const SWARM_CSS_FILES = readdirSync(SWARM_DIST_DIR)
  .filter((f) => f.endsWith('.css'))
  .sort();

const STORE_ID = 'default';
const STORE_UID = 'uid-task9-sync';
const SCHEMA_VERSION = 1;
const UI_VERSION = 't9-v1';

interface StoreNode {
  id: string;
  tags: string[];
  owner: string;
  body: Record<string, unknown>;
  version: number;
  updated_at: number;
}

interface StoreEdge {
  src: string;
  dst: string;
  kind: string;
  created_at: number;
}

interface StoreRow {
  pk: string | number;
  columns: Record<string, unknown>;
  version: number;
}

interface WireEvent {
  store_id: string;
  seq: number;
  kind: string;
  actor: string;
  target: string;
  payload: Record<string, unknown>;
  created_at: number;
  client_op_id?: string;
}

interface SseClient {
  id: number;
  sid: string;
  res: ServerResponse;
  frozen: boolean;
}

function unSql(v: unknown): unknown {
  if (v === null || v === undefined || v === 'Null') return null;
  if (typeof v === 'object' && !Array.isArray(v)) {
    const o = v as Record<string, unknown>;
    if ('Text' in o) return o['Text'];
    if ('Int' in o) return o['Int'];
    if ('Real' in o) return o['Real'];
    if ('Bool' in o) return o['Bool'];
    if ('Json' in o) return JSON.stringify(o['Json']);
  }
  return v;
}

function normTags(tags: readonly unknown[]): string[] {
  const out = new Set<string>();
  for (const t of tags) {
    if (typeof t === 'string' && t.trim()) out.add(t.trim().toLowerCase());
  }
  return [...out].sort();
}

function mergePatch(
  base: Record<string, unknown>,
  patch: Record<string, unknown>,
): Record<string, unknown> {
  const out = {...base};
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else if (
      v &&
      typeof v === 'object' &&
      !Array.isArray(v) &&
      out[k] &&
      typeof out[k] === 'object' &&
      !Array.isArray(out[k])
    ) {
      out[k] = mergePatch(
        out[k] as Record<string, unknown>,
        v as Record<string, unknown>,
      );
    } else {
      out[k] = structuredClone(v);
    }
  }
  return out;
}

/** Minimal shared in-memory Store server matching `/api/read`, `/api/commit`, and `/api/events`. */
class SharedStoreServer {
  nodes = new Map<string, StoreNode>();
  edges = new Map<string, StoreEdge>();
  tables = new Map<string, Map<string, StoreRow>>();
  events: WireEvent[] = [];
  dedup = new Map<string, {head_seq: number; nodes: StoreNode[]; table_rows: unknown[]}>();
  clients = new Set<SseClient>();
  frozenSids = new Set<string>();
  blockedSids = new Set<string>();
  suppressReplaySids = new Set<string>();
  commitGate: ((clientOpId: string) => Promise<void> | void) | null = null;
  feedCursorGate: (() => Promise<void> | void) | null = null;
  channelFeedGate: ((sid: string, channel: string, url: URL) => Promise<void> | void) | null = null;
  channelFeedLog: Array<{sid: string; channel: string; beforeTs: string | null; limit: number}> = [];
  headSeq = 0;
  floorSeq = 0;
  nextClientId = 1;
  lastTs = Date.UTC(2026, 11, 20, 12, 0, 0);
  readCounts = new Map<string, number>();

  tick(): number {
    this.lastTs = Math.max(Date.now(), this.lastTs + 2);
    return this.lastTs;
  }

  private edgeKey(src: string, kind: string, dst: string): string {
    return `${src}\0${kind}\0${dst}`;
  }

  private tableOf(name: string): Map<string, StoreRow> {
    let m = this.tables.get(name);
    if (!m) {
      m = new Map();
      this.tables.set(name, m);
    }
    return m;
  }

  private emit(
    kind: string,
    target: string,
    payload: Record<string, unknown>,
    actor: string,
    createdAt: number,
    clientOpId?: string,
  ): void {
    this.headSeq += 1;
    const ev: WireEvent = {
      store_id: STORE_ID,
      seq: this.headSeq,
      kind,
      actor,
      target,
      payload,
      created_at: createdAt,
      ...(clientOpId ? {client_op_id: clientOpId} : {}),
    };
    this.events.push(ev);
    for (const c of [...this.clients]) {
      if (c.frozen || this.frozenSids.has(c.sid)) continue;
      this.writeSse(c, 'store_event', ev);
    }
  }

  writeSse(c: SseClient, event: string, data: unknown): void {
    try {
      c.res.write(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`);
    } catch {
      this.clients.delete(c);
    }
  }

  metaHeaders(): Record<string, string> {
    return {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
      'x-imp-store-seq': String(this.headSeq),
      'x-imp-store-uid': STORE_UID,
      'x-imp-store-schema-version': String(SCHEMA_VERSION),
      'x-imp-store-floor-seq': String(this.floorSeq),
    };
  }

  commit(
    clientOpId: string,
    preconditions: readonly Record<string, unknown>[],
    ops: readonly Record<string, unknown>[],
    actor = 'human:alice',
  ): {status: number; body: Record<string, unknown>} {
    const prev = this.dedup.get(clientOpId);
    if (prev) return {status: 200, body: {...prev, deduped: true}};

    for (const pre of preconditions) {
      if ('NodeVersion' in pre) {
        const nv = pre['NodeVersion'] as {id: string; expected: number};
        const cur = this.nodes.get(nv.id);
        const actual = cur?.version ?? 0;
        if (actual !== nv.expected) {
          return {
            status: 409,
            body: {
              error: `version mismatch on ${nv.id}: expected ${nv.expected}, got ${actual}`,
              server_version: actual,
              server_record: cur ?? null,
            },
          };
        }
      }
    }

    const outNodes: StoreNode[] = [];
    const outRows: Array<{table: string; pk: string | number; row: StoreRow}> = [];
    const ts = this.tick();

    for (const op of ops) {
      if ('PutNode' in op) {
        const p = op['PutNode'] as {
          id?: string;
          tags?: string[];
          owner?: string;
          body: Record<string, unknown>;
        };
        const id = p.id?.trim() || `node-${this.headSeq + 1}`;
        const cur = this.nodes.get(id);
        const node: StoreNode = {
          id,
          tags: normTags(p.tags ?? cur?.tags ?? []),
          owner: p.owner ?? cur?.owner ?? actor,
          body: structuredClone(p.body ?? {}),
          version: (cur?.version ?? 0) + 1,
          updated_at: ts,
        };
        this.nodes.set(id, node);
        outNodes.push(node);
        this.emit('node.put', id, {...node}, actor, ts, clientOpId);
      } else if ('PatchNode' in op) {
        const p = op['PatchNode'] as {id: string; patch: Record<string, unknown>};
        const cur = this.nodes.get(p.id);
        if (!cur) continue;
        const node: StoreNode = {
          ...cur,
          body: mergePatch(cur.body, p.patch),
          version: cur.version + 1,
          updated_at: ts,
        };
        this.nodes.set(p.id, node);
        outNodes.push(node);
        this.emit('node.put', p.id, {...node}, actor, ts, clientOpId);
      } else if ('DeleteNode' in op) {
        const p = op['DeleteNode'] as {id: string};
        const cur = this.nodes.get(p.id);
        const ver = (cur?.version ?? 0) + 1;
        this.nodes.delete(p.id);
        for (const [ek, e] of [...this.edges]) {
          if (e.src === p.id || e.dst === p.id || e.dst === `node:${p.id}`) {
            this.edges.delete(ek);
          }
        }
        this.emit('node.deleted', p.id, {id: p.id, version: ver}, actor, ts, clientOpId);
      } else if ('AddTags' in op || 'RemoveTags' in op) {
        const add = 'AddTags' in op;
        const p = (add ? op['AddTags'] : op['RemoveTags']) as {
          id: string;
          tags: string[];
        };
        const cur = this.nodes.get(p.id);
        if (!cur) continue;
        const delta = new Set(normTags(p.tags));
        const tags = add
          ? normTags([...cur.tags, ...delta])
          : cur.tags.filter((t) => !delta.has(t));
        const node: StoreNode = {...cur, tags, version: cur.version + 1, updated_at: ts};
        this.nodes.set(p.id, node);
        outNodes.push(node);
        this.emit(
          add ? 'node.tags_added' : 'node.tags_removed',
          p.id,
          {id: p.id, tags, version: node.version},
          actor,
          ts,
          clientOpId,
        );
      } else if ('PutEdge' in op) {
        const p = op['PutEdge'] as {src: string; dst: string; kind?: string};
        const kind = p.kind ?? '';
        const edge: StoreEdge = {src: p.src, dst: p.dst, kind, created_at: ts};
        this.edges.set(this.edgeKey(p.src, kind, p.dst), edge);
        this.emit('edge.put', p.src, {src: p.src, dst: p.dst, kind}, actor, ts, clientOpId);
      } else if ('DeleteEdge' in op) {
        const p = op['DeleteEdge'] as {src: string; dst: string; kind?: string};
        const kind = p.kind ?? '';
        this.edges.delete(this.edgeKey(p.src, kind, p.dst));
        this.emit('edge.deleted', p.src, {src: p.src, dst: p.dst, kind}, actor, ts, clientOpId);
      } else if ('TablePut' in op) {
        const p = op['TablePut'] as {
          table: string;
          pk: unknown;
          values: Record<string, unknown>;
          silent?: boolean;
        };
        const pk = unSql(p.pk) as string | number;
        const tbl = this.tableOf(p.table);
        const cur = tbl.get(String(pk));
        const columns: Record<string, unknown> = {};
        for (const [k, v] of Object.entries(p.values ?? {})) columns[k] = unSql(v);
        if (p.table === 'message_reactions' && cur && cur.columns['created_at'] != null) {
          columns['created_at'] = cur.columns['created_at'];
        }
        const row: StoreRow = {pk, columns, version: (cur?.version ?? 0) + 1};
        tbl.set(String(pk), row);
        outRows.push({table: p.table, pk, row});
        // Mirrors packages/swarm/src/reactions.rs: force silent=false on reaction tables.
        const forceEmit =
          p.table === 'message_reactions' || p.table === 'reaction_catalog';
        if (forceEmit || !p.silent) {
          this.emit(
            'table.put',
            `${p.table}:${pk}`,
            {table: p.table, pk, row},
            actor,
            ts,
            clientOpId,
          );
        }
      } else if ('TableDelete' in op) {
        const p = op['TableDelete'] as {
          table: string;
          pk: unknown;
          silent?: boolean;
        };
        const pk = unSql(p.pk) as string | number;
        this.tableOf(p.table).delete(String(pk));
        const forceEmit =
          p.table === 'message_reactions' || p.table === 'reaction_catalog';
        if (forceEmit || !p.silent) {
          this.emit(
            'table.deleted',
            `${p.table}:${pk}`,
            {table: p.table, pk},
            actor,
            ts,
            clientOpId,
          );
        }
      }
    }

    const body = {head_seq: this.headSeq, nodes: outNodes, table_rows: outRows};
    this.dedup.set(clientOpId, body);
    return {status: 200, body};
  }

  evalRead(req: unknown): unknown {
    if (req === 'SyncMeta') {
      return {
        SyncMeta: {
          store_uid: STORE_UID,
          schema_version: SCHEMA_VERSION,
          head_seq: this.headSeq,
          events_floor_seq: this.floorSeq,
        },
      };
    }
    const o = (req ?? {}) as Record<string, unknown>;
    if ('Snapshot' in o) {
      const reads = ((o['Snapshot'] as {reads?: unknown[]})?.reads ?? []);
      return {
        Snapshot: {
          store_uid: STORE_UID,
          schema_version: SCHEMA_VERSION,
          seq: this.headSeq,
          events_floor_seq: this.floorSeq,
          results: reads.map((r) => this.evalRead(r)),
        },
      };
    }
    if ('Node' in o) {
      const id = (o['Node'] as {id: string}).id;
      return {Node: this.nodes.get(id) ?? null};
    }
    if ('Nodes' in o) {
      const q = (o['Nodes'] as {
        owner?: string;
        tags?: string[];
        any_tags?: string[];
        exclude_tags?: string[];
        limit?: number;
      }) ?? {};
      let xs = [...this.nodes.values()].filter((n) => {
        if (q.owner && n.owner !== q.owner) return false;
        if (q.tags?.length && !q.tags.every((t) => n.tags.includes(t))) return false;
        if (q.any_tags?.length && !q.any_tags.some((t) => n.tags.includes(t))) return false;
        if (q.exclude_tags?.length && q.exclude_tags.some((t) => n.tags.includes(t))) return false;
        return true;
      });
      xs.sort((a, b) => b.updated_at - a.updated_at || b.id.localeCompare(a.id));
      const lim = Math.min(500, Math.max(1, typeof q.limit === 'number' ? Math.trunc(q.limit) : 100));
      xs = xs.slice(0, lim);
      return {Nodes: xs};
    }
    if ('Edges' in o) {
      const q = (o['Edges'] as {src?: string | null; dst?: string | null; kind?: string}) ?? {};
      const xs = [...this.edges.values()].filter((e) => {
        if (q.src && e.src !== q.src) return false;
        if (q.dst && e.dst !== q.dst) return false;
        if (q.kind && e.kind !== q.kind) return false;
        return true;
      });
      return {Edges: xs};
    }
    if ('TableGet' in o) {
      const q = o['TableGet'] as {table: string; pk: unknown};
      const pk = String(unSql(q.pk));
      return {TableRow: this.tableOf(q.table).get(pk) ?? null};
    }
    if ('TableQuery' in o) {
      const q = o['TableQuery'] as {
        table: string;
        query?: {order_by?: Array<{column: string; desc?: boolean}>; limit?: number};
      };
      let xs = [...this.tableOf(q.table).values()];
      const ord = q.query?.order_by ?? [];
      if (ord.length) {
        xs.sort((a, b) => {
          for (const ob of ord) {
            const av = (a.columns[ob.column] ?? '') as string | number;
            const bv = (b.columns[ob.column] ?? '') as string | number;
            if (av !== bv) return (av < bv ? -1 : 1) * (ob.desc ? -1 : 1);
          }
          return 0;
        });
      }
      if (typeof q.query?.limit === 'number') xs = xs.slice(0, q.query.limit);
      return {TableRows: xs};
    }
    if ('TagCounts' in o) return {TagCounts: []};
    return {};
  }

  freezeSid(sid: string, frozen: boolean): void {
    if (frozen) {
      this.frozenSids.add(sid);
      for (const c of this.clients) if (c.sid === sid) c.frozen = true;
    } else {
      this.frozenSids.delete(sid);
      for (const c of this.clients) if (c.sid === sid) c.frozen = false;
    }
  }

  dropSid(sid: string): number {
    let n = 0;
    for (const c of [...this.clients]) {
      if (c.sid !== sid) continue;
      this.clients.delete(c);
      c.res.destroy();
      n += 1;
    }
    return n;
  }

  activeSids(): string[] {
    return [...new Set([...this.clients].map((c) => c.sid))].sort();
  }
}

function readCookieSid(req: IncomingMessage): string {
  const raw = req.headers.cookie ?? '';
  const m = /(?:^|;\s*)imp_sid=([a-z0-9_-]+)/i.exec(raw);
  return m?.[1] ?? 'anon';
}

async function readJsonBody(req: IncomingMessage): Promise<unknown> {
  const chunks: Buffer[] = [];
  for await (const ch of req) chunks.push(Buffer.isBuffer(ch) ? ch : Buffer.from(ch));
  const txt = Buffer.concat(chunks).toString('utf8');
  return txt ? JSON.parse(txt) : {};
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
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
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
  return JSON.stringify({imports}).replace(/</g, '\\u003c');
}

function buildHtml(origin: string, sid: string, initialSearch = '/', bootOffline = false): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `  <link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  const swCss = SWARM_CSS_FILES
    .map((c) => `  <link rel="stylesheet" href="${origin}/plugin-assets/swarm/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="warm-paper" data-scheme="light" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-user-name" content="alice" data-source="header">
  <title>task-9 cross-session sync (${sid})</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${wbCss}
${swCss}
  <style>
    html, body, #imp-root { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; overflow: hidden; }
  </style>
  <script type="importmap">${buildImportMap(origin)}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module">
    import { mountWorkbench, createMemoryUrlDriver } from '@plugin/workbench/index.js';
    const bootNonce = '${sid}-' + Math.random().toString(36).slice(2);
    const root = document.getElementById('imp-root');
    const bootOffline = ${bootOffline ? 'true' : 'false'};
    if (bootOffline) {
      Object.defineProperty(navigator, 'onLine', { configurable: true, get: () => false });
    }
    const wb = mountWorkbench(root, {
      connectEvents: true,
      loadPlugins: true,
      uiVersion: '${UI_VERSION}',
      url: createMemoryUrlDriver(${JSON.stringify(initialSearch).replace(/</g, '\\u003c')}),
      draftPersistence: { loadSync: () => ({}), save: () => {} },
    });
    if (bootOffline) {
      const forceOff = () => {
        wb.setOnline(false);
        window.dispatchEvent(new Event('offline'));
      };
      forceOff();
      window.addEventListener('pageshow', () => queueMicrotask(forceOff));
      void wb.state.ready.then(() => queueMicrotask(forceOff));
    }
    window.__t9 = {
      sid: '${sid}',
      bootNonce,
      wb,
      async commit(clientOpId, ops, preconditions = []) {
        const r = await fetch('/api/commit', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ client_op_id: clientOpId, preconditions, ops }),
        });
        const j = await r.json();
        if (!r.ok) throw new Error('commit failed: ' + JSON.stringify(j));
        return j;
      },
      setVisibility(state) {
        Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
        Object.defineProperty(document, 'hidden', { configurable: true, get: () => state === 'hidden' });
        document.dispatchEvent(new Event('visibilitychange'));
      },
      firePageShow(persisted = true) {
        window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted }));
      },
    };
  </script>
</body>
</html>`;
}

class CdpClient {
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, {res: (v: unknown) => void; rej: (e: Error) => void}>();
  private listeners = new Map<string, Array<(p: Record<string, unknown>, sessionId?: string) => void>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        sessionId?: string;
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
          fn(msg.params ?? {}, msg.sessionId);
        }
      }
    });
  }

  static async connect(url: string): Promise<CdpClient> {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), {once: true});
      ws.addEventListener('error', () => rej(new Error(`WebSocket error: ${url}`)), {once: true});
    });
    return new CdpClient(ws);
  }

  on(method: string, fn: (p: Record<string, unknown>, sessionId?: string) => void): void {
    const arr = this.listeners.get(method) ?? [];
    arr.push(fn);
    this.listeners.set(method, arr);
  }

  send<T = unknown>(
    method: string,
    params: Record<string, unknown> = {},
    sessionId?: string,
  ): Promise<T> {
    const id = this.nextId++;
    return new Promise<T>((res, rej) => {
      this.pending.set(id, {res: res as (v: unknown) => void, rej});
      this.ws.send(JSON.stringify({id, method, params, ...(sessionId ? {sessionId} : {})}));
    });
  }

  close(): void {
    try { this.ws.close(); } catch { /* ignore */ }
  }
}

class PageSession {
  readonly label: string;
  readonly client: CdpClient;
  readonly sessionId: string;
  readonly contextId: string;
  readonly targetId: string;
  loads = 0;
  bootNonce = '';

  constructor(label: string, client: CdpClient, sessionId: string, contextId: string, targetId: string) {
    this.label = label;
    this.client = client;
    this.sessionId = sessionId;
    this.contextId = contextId;
    this.targetId = targetId;
  }

  send<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    return this.client.send<T>(method, params, this.sessionId);
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const out = await this.send<{
      result?: {value?: T};
      exceptionDetails?: {text?: string; exception?: {description?: string}};
    }>('Runtime.evaluate', {expression, awaitPromise: true, returnByValue: true});
    if (out.exceptionDetails) {
      throw new Error(
        `[${this.label}] ${out.exceptionDetails.exception?.description ?? out.exceptionDetails.text ?? 'eval failed'}`,
      );
    }
    return out.result?.value as T;
  }

  async waitFor(expr: string, desc: string, timeoutMs = 8_000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await this.eval<boolean>(`Boolean(${expr})`)) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`[${this.label}] timed out waiting for: ${desc}`);
  }

  async waitFrames(n = 3): Promise<void> {
    await this.eval(
      `new Promise((r) => { let k = ${n}; const s = () => (--k <= 0 ? r() : requestAnimationFrame(s)); requestAnimationFrame(s); })`,
    );
  }

  async assertNoReload(): Promise<void> {
    const cur = await this.eval<string>('window.__t9?.bootNonce ?? ""');
    assert.equal(cur, this.bootNonce, `[${this.label}] page must not reload`);
    assert.equal(this.loads, 1, `[${this.label}] expected exactly 1 initial load event`);
  }

  async saveShot(name: string): Promise<void> {
    if (!SHOTS_DIR) return;
    mkdirSync(SHOTS_DIR, {recursive: true});
    const {data} = await this.send<{data: string}>('Page.captureScreenshot', {format: 'png'});
    writeFileSync(join(SHOTS_DIR, `${name}.png`), Buffer.from(data, 'base64'));
  }
}

async function waitUntil(fn: () => boolean, desc: string, timeoutMs = 8_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fn()) return;
    await new Promise((r) => setTimeout(r, 40));
  }
  throw new Error(`timed out waiting for: ${desc}`);
}

describe(
  'task-9 two-session mobile (375x812) <-> desktop (1440x900) live SSE sync (CDP)',
  {skip: SKIP_CDP},
  () => {
    const store = new SharedStoreServer();
    let server: Server | null = null;
    let chrome: ChildProcess | null = null;
    let browser: CdpClient | null = null;
    let mobile!: PageSession;
    let desktop!: PageSession;
    let profileDir = '';
    let origin = '';
    const errors: string[] = [];

    before(async () => {
      if (!CHROME_BIN) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');

      // Seed actor, plugin channels, 28 scrollable main messages, and 1 ops message.
      const baseTs = Date.UTC(2026, 11, 20, 10, 0, 0);
      const seedOps: Array<Record<string, unknown>> = [
        {
          PutNode: {
            id: 'agent:worker1',
            tags: ['actor', 'agent', 'role:worker', 'online'],
            owner: 'agent:worker1',
            body: {
              name: 'worker1',
              role: 'worker',
              status: 'idle',
              heartbeat_ms: Date.now(),
              spec: {role: 'worker', model: 'test-model'},
            },
          },
        },
        {
          PutNode: {
            id: 'channel:imp::ops',
            tags: ['channel', 'plugin_channel'],
            owner: 'store',
            body: {
              name: 'imp::ops',
              plugin: 'ops',
              source: 'plugin',
              label: 'imp::ops',
              description: 'Ops notifications',
              enabled: true,
              show_in_chat: true,
              route_about_tags: ['task'],
              order: 10,
            },
          },
        },
        {
          PutNode: {
            id: 'channel:imp::solo',
            tags: ['channel', 'plugin_channel'],
            owner: 'store',
            body: {
              name: 'imp::solo',
              plugin: 'solo',
              source: 'plugin',
              label: 'imp::solo',
              description: 'Single-message delete check',
              enabled: true,
              show_in_chat: true,
              order: 20,
            },
          },
        },
      ];
      for (let i = 1; i <= 26; i++) {
        seedOps.push({
          PutNode: {
            id: `msg-seed-${i}`,
            tags: ['message'],
            owner: i % 2 === 0 ? 'agent:worker1' : 'human:alice',
            body: {
              author: i % 2 === 0 ? 'agent:worker1' : 'human:alice',
              text: `Seeded history line #${i} — checking scroll preservation across live updates.`,
              created_at: baseTs + i * 6 * 60_000,
            },
          },
        });
      }
      seedOps.push(
        {
          PutNode: {
            id: 'msg-root',
            tags: ['message'],
            owner: 'agent:worker1',
            body: {
              author: 'agent:worker1',
              text: 'Shared root thread anchor',
              created_at: baseTs + 27 * 6 * 60_000,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-ephem-root',
            tags: ['message'],
            owner: 'agent:worker1',
            body: {
              author: 'agent:worker1',
              text: 'Ephemeral thread root to delete',
              created_at: baseTs + 28 * 6 * 60_000,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-ops-1',
            tags: ['message', 'channel:imp::ops'],
            owner: 'agent:worker1',
            body: {
              author: 'agent:worker1',
              channel: 'imp::ops',
              text: 'Initial ops message',
              created_at: baseTs + 29 * 6 * 60_000,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-solo-1',
            tags: ['message', 'channel:imp::solo'],
            owner: 'agent:worker1',
            body: {
              author: 'agent:worker1',
              channel: 'imp::solo',
              text: 'Only message in solo',
              created_at: baseTs + 30 * 6 * 60_000,
            },
          },
        },
      );
      store.commit('seed-t9', [], seedOps, 'store');

      server = createServer(async (req, res) => {
        const url = new URL(req.url ?? '/', 'http://127.0.0.1');
        const sid = readCookieSid(req);

        if (url.pathname === '/') {
          const pageSid = (url.searchParams.get('sid') || 'anon').replace(/[^a-z0-9_-]/gi, '');
          const initSearch = url.searchParams.get('init') ?? '/';
          const bootOffline = url.searchParams.get('offline') === '1';
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'set-cookie': `imp_sid=${pageSid}; Path=/; SameSite=Lax`,
            'cache-control': 'no-store',
          });
          res.end(buildHtml(origin, pageSid, initSearch, bootOffline));
          return;
        }
        if (url.pathname === '/api/auth/status') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({auth_required: false, authenticated: true}));
          return;
        }
        if (url.pathname === '/api/version') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({ui_version: UI_VERSION, boot_id: 'boot-t9'}));
          return;
        }
        if (url.pathname === '/api/mvp/plugins') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(
            JSON.stringify({
              enabled: [
                {
                  name: 'swarm',
                  trust: 'first-party',
                  ring: 'ring1a',
                  entryUrl: '/plugin-assets/swarm/index.js',
                  styleUrls: SWARM_CSS_FILES.map((c) => `/plugin-assets/swarm/${c}`),
                  omnibox: {enabled: true, nodeTags: OMNIBOX_NODE_TAGS},
                  pages: [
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
                  ],
                },
              ],
              disabled: [],
              user_name: 'alice',
              attachmentSources: [],
            }),
          );
          return;
        }
        if (url.pathname === '/api/settings') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({sections: [], pending_restart_keys: [], pendingRestartKeys: []}));
          return;
        }
        if (url.pathname === '/api/attachments/sources') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({sources: []}));
          return;
        }
        if (url.pathname === '/api/models/catalog') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({models: [], providers: []}));
          return;
        }
        if (url.pathname === '/api/roles/pools') {
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({pools: []}));
          return;
        }
        if (url.pathname === '/api/blobs/shipit.svg') {
          res.writeHead(200, {'content-type': 'image/svg+xml'});
          res.end('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6" fill="currentColor"/></svg>');
          return;
        }
        if (url.pathname === '/api/feed' && req.method === 'GET') {
          const reqRootId = (url.searchParams.get('thread_root_id') ?? '').trim();
          const reqChannel = (url.searchParams.get('channel') ?? '').trim();
          const lim = Math.min(100, Math.max(1, Number(url.searchParams.get('limit') ?? '75') || 75));
          const beforeTsRaw = url.searchParams.get('before_ts');
          const beforeTs = beforeTsRaw !== null && /^-?\d+$/.test(beforeTsRaw) ? Number(beforeTsRaw) : null;
          const beforeId = (url.searchParams.get('before_id') ?? '').trim() || null;
          if (!reqRootId) {
            if (!reqChannel) {
              res.writeHead(400, {'content-type': 'application/json'});
              res.end(JSON.stringify({ok: false, error: 'thread_root_id or channel required'}));
              return;
            }
            store.channelFeedLog.push({sid, channel: reqChannel, beforeTs: beforeTsRaw, limit: lim});
            if (store.channelFeedGate) {
              await store.channelFeedGate(sid, reqChannel, url);
            }
            const replySrcs = new Set(
              [...store.edges.values()]
                .filter((e) => (e.kind === 'reply_to' || e.kind === 'replies_to') && e.dst.startsWith('node:'))
                .map((e) => e.src),
            );
            const roots = [...store.nodes.values()]
              .filter((n) => (n.tags.includes('message') || n.tags.includes('post'))
                && !replySrcs.has(n.id)
                && typeof n.body['reply_to'] !== 'string'
                && ((n.tags.find((t) => t.startsWith('channel:'))?.slice(8)
                  ?? (typeof n.body['channel'] === 'string' ? n.body['channel'].trim() : '')) || 'main') === reqChannel)
              .sort((a, b) => a.updated_at - b.updated_at || a.id.localeCompare(b.id));
            const filteredRoots = beforeTs === null
              ? roots
              : roots.filter((n) => n.updated_at < beforeTs || (n.updated_at === beforeTs && beforeId !== null && n.id < beforeId));
            const chHasMore = filteredRoots.length > lim;
            const chPage = filteredRoots.slice(Math.max(0, filteredRoots.length - lim));
            const replySummaries: Record<string, {count: number; last_reply_at: number; last_reply_id: string; authors: string[]}> = {};
            for (const r of chPage) {
              const dst = `node:${r.id}`;
              const reps = [...store.edges.values()]
                .filter((e) => (e.kind === 'reply_to' || e.kind === 'replies_to') && e.dst === dst)
                .map((e) => ({e, n: store.nodes.get(e.src)}))
                .filter((x): x is {e: StoreEdge; n: StoreNode} => Boolean(x.n))
                .sort((a, b) => a.e.created_at - b.e.created_at || (a.n.id < b.n.id ? -1 : a.n.id > b.n.id ? 1 : 0));
              if (reps.length === 0) continue;
              const last = reps[reps.length - 1]!;
              const authors: string[] = [];
              for (const x of reps) {
                const auth = (typeof x.n.body['author'] === 'string' && x.n.body['author']) || x.n.owner;
                if (auth && !authors.includes(auth) && authors.length < 3) authors.push(auth);
              }
              replySummaries[r.id] = {
                count: reps.length,
                last_reply_at: last.e.created_at,
                last_reply_id: last.n.id,
                authors,
              };
            }
            res.writeHead(200, {'content-type': 'application/json'});
            res.end(JSON.stringify({
              ok: true,
              channel: reqChannel,
              posts: chPage,
              edges: [],
              reply_summaries: replySummaries,
              has_more: chHasMore,
              next_cursor: chHasMore && chPage[0] ? {before_ts: chPage[0].updated_at, before_id: chPage[0].id} : null,
            }));
            return;
          }
          if (beforeTs !== null && store.feedCursorGate) {
            await store.feedCursorGate();
          }
          let cur = store.nodes.get(reqRootId) ?? null;
          const seenUp = new Set<string>();
          for (let hops = 0; cur && hops < 32 && !seenUp.has(cur.id); hops++) {
            seenUp.add(cur.id);
            const parentEdge = [...store.edges.values()].find(
              (e) => e.src === cur!.id && (e.kind === 'reply_to' || e.kind === 'replies_to') && e.dst.startsWith('node:'),
            );
            const parentId = parentEdge
              ? parentEdge.dst.slice(5)
              : (typeof cur.body['reply_to'] === 'string' ? cur.body['reply_to'].trim().replace(/^node:/, '') : '');
            const parent = parentId ? store.nodes.get(parentId) ?? null : null;
            if (!parent) break;
            cur = parent;
          }
          if (!cur) {
            res.writeHead(404, {'content-type': 'application/json'});
            res.end(JSON.stringify({ok: false, error: 'thread root not found'}));
            return;
          }
          const root = cur;
          const visited = new Set<string>([root.id]);
          const q = [root.id];
          const allReplies: StoreNode[] = [];
          const allEdges: StoreEdge[] = [];
          while (q.length > 0) {
            const targetId = q.pop()!;
            const dst = `node:${targetId}`;
            for (const e of store.edges.values()) {
              if ((e.kind === 'reply_to' || e.kind === 'replies_to') && e.dst === dst && !visited.has(e.src)) {
                const rep = store.nodes.get(e.src);
                if (!rep) continue;
                visited.add(e.src);
                allEdges.push(e);
                allReplies.push(rep);
                q.push(rep.id);
              }
            }
          }
          allReplies.sort((a, b) => a.updated_at - b.updated_at || a.id.localeCompare(b.id));
          const filtered = beforeTs === null
            ? allReplies
            : allReplies.filter((n) => n.updated_at < beforeTs || (n.updated_at === beforeTs && beforeId !== null && n.id < beforeId));
          const hasMore = filtered.length > lim;
          const page = filtered.slice(Math.max(0, filtered.length - lim));
          const pageIds = new Set(page.map((n) => n.id));
          const chTag = root.tags.find((t) => t.startsWith('channel:'))?.slice(8)
            ?? (typeof root.body['channel'] === 'string' ? root.body['channel'].trim() : '')
            ?? '';
          res.writeHead(200, {'content-type': 'application/json'});
          res.end(JSON.stringify({
            ok: true,
            channel: chTag || 'main',
            thread_root_id: root.id,
            root,
            replies: page,
            has_more: hasMore,
            next_cursor: hasMore && page[0] ? {before_ts: page[0].updated_at, before_id: page[0].id} : null,
            edges: allEdges.filter((e) => pageIds.has(e.src)),
            reactions: {},
          }));
          return;
        }
        if (url.pathname === '/api/read' && req.method === 'POST') {
          const body = await readJsonBody(req);
          store.readCounts.set(sid, (store.readCounts.get(sid) ?? 0) + 1);
          res.writeHead(200, store.metaHeaders());
          res.end(JSON.stringify(store.evalRead(body)));
          return;
        }
        if (url.pathname === '/api/commit' && req.method === 'POST') {
          const body = (await readJsonBody(req)) as {
            client_op_id: string;
            preconditions?: Array<Record<string, unknown>>;
            ops?: Array<Record<string, unknown>>;
          };
          if (store.commitGate) await store.commitGate(body.client_op_id);
          const out = store.commit(
            body.client_op_id,
            body.preconditions ?? [],
            body.ops ?? [],
            'human:alice',
          );
          res.writeHead(out.status, store.metaHeaders());
          res.end(JSON.stringify(out.body));
          return;
        }
        if (url.pathname === '/api/events') {
          if (store.blockedSids.has(sid)) {
            res.destroy();
            return;
          }
          const cursors = url.searchParams.get('cursors') ?? '';
          const sinceParam = url.searchParams.get('since');
          let since: number | null = null;
          if (cursors) {
            const m = /\.(\d+)(?:@\d+)?$/.exec(cursors.split(',')[0]!);
            if (m?.[1]) since = Number(m[1]);
          } else if (sinceParam && /^\d+$/.test(sinceParam) && Number(sinceParam) > 0) {
            since = Number(sinceParam);
          }
          res.writeHead(200, {
            'content-type': 'text/event-stream; charset=utf-8',
            'cache-control': 'no-cache, no-transform',
            connection: 'keep-alive',
          });
          const client: SseClient = {
            id: store.nextClientId++,
            sid,
            res,
            frozen: store.frozenSids.has(sid),
          };
          store.clients.add(client);
          req.on('close', () => { store.clients.delete(client); });
          store.writeSse(client, 'hello', {
            store_id: STORE_ID,
            store_uid: STORE_UID,
            schema_version: SCHEMA_VERSION,
            head_seq: store.headSeq,
            events_floor_seq: store.floorSeq,
            boot_id: 'boot-t9',
            ui_version: UI_VERSION,
          });
          if (since !== null && !store.suppressReplaySids.has(sid)) {
            if (since < store.floorSeq) {
              store.writeSse(client, 'resync', {
                store_id: STORE_ID,
                store_uid: STORE_UID,
                schema_version: SCHEMA_VERSION,
                head_seq: store.headSeq,
                events_floor_seq: store.floorSeq,
                reason: 'gap_exceeded',
              });
            } else {
              for (const ev of store.events) {
                if (ev.seq > since) store.writeSse(client, 'store_event', ev);
              }
            }
          }
          return;
        }
        const assetPrefix = `/assets/${MANIFEST_HASH}/`;
        if (url.pathname.startsWith(assetPrefix)) {
          const fp = resolveUiAsset(url.pathname.slice(assetPrefix.length));
          if (fp) {
            res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'});
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/swarm/')) {
          const fp = resolve(SWARM_DIST_DIR, url.pathname.slice('/plugin-assets/swarm/'.length));
          if (fp.startsWith(`${SWARM_DIST_DIR}/`) && existsSync(fp)) {
            res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'});
            res.end(readFileSync(fp));
            return;
          }
        }
        if (url.pathname.startsWith('/plugin-assets/workbench/')) {
          const rel = url.pathname.slice('/plugin-assets/workbench/'.length);
          const base = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
          const fp = resolve(base, rel);
          if (fp.startsWith(`${base}/`) && existsSync(fp)) {
            res.writeHead(200, {'content-type': MIME[extname(fp)] ?? 'application/octet-stream'});
            res.end(readFileSync(fp));
            return;
          }
        }
        res.writeHead(404);
        res.end('not found');
      });

      await new Promise<void>((r) => server!.listen(0, '127.0.0.1', r));
      origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

      const tmpRoot = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
      profileDir = mkdtempSync(join(existsSync(tmpRoot) ? tmpRoot : tmpdir(), 'imp-t9-cdp-'));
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
          '--disable-background-timer-throttling',
          '--disable-renderer-backgrounding',
          '--remote-debugging-port=0',
          `--user-data-dir=${profileDir}`,
          'about:blank',
        ],
        {stdio: ['ignore', 'ignore', 'pipe']},
      );
      const browserWs = await new Promise<string>((res, rej) => {
        let buf = '';
        const timer = setTimeout(() => rej(new Error(`Chrome startup timeout: ${buf}`)), 20_000);
        chrome!.stderr!.on('data', (chunk: Buffer) => {
          buf += chunk.toString('utf8');
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
          if (m?.[1]) { clearTimeout(timer); res(m[1]); }
        });
        chrome!.once('exit', (code) => {
          clearTimeout(timer);
          rej(new Error(`Chrome exited (${code}): ${buf}`));
        });
      });

      browser = await CdpClient.connect(browserWs);
      const bySession = new Map<string, PageSession>();
      browser.on('Page.loadEventFired', (_p, sid) => {
        const ps = sid ? bySession.get(sid) : undefined;
        if (ps) ps.loads += 1;
      });
      browser.on('Runtime.exceptionThrown', (p, sid) => {
        const lbl = (sid && bySession.get(sid)?.label) || 'browser';
        const d = p['exceptionDetails'] as {text?: string; exception?: {description?: string}} | undefined;
        errors.push(`[${lbl}] exception: ${d?.exception?.description ?? d?.text ?? 'unknown'}`);
      });
      browser.on('Runtime.consoleAPICalled', (p, sid) => {
        if (p['type'] !== 'error') return;
        const lbl = (sid && bySession.get(sid)?.label) || 'browser';
        const args = (p['args'] as Array<{value?: unknown; description?: string}> | undefined) ?? [];
        errors.push(`[${lbl}] console.error: ${args.map((a) => a.description ?? String(a.value)).join(' ')}`);
      });

      const openIsolated = async (
        label: string,
        width: number,
        height: number,
        isMobile: boolean,
      ): Promise<PageSession> => {
        const {browserContextId} = await browser!.send<{browserContextId: string}>(
          'Target.createBrowserContext',
        );
        const {targetId} = await browser!.send<{targetId: string}>('Target.createTarget', {
          url: 'about:blank',
          browserContextId,
        });
        const {sessionId} = await browser!.send<{sessionId: string}>('Target.attachToTarget', {
          targetId,
          flatten: true,
        });
        const ps = new PageSession(label, browser!, sessionId, browserContextId, targetId);
        bySession.set(sessionId, ps);
        await ps.send('Runtime.enable');
        await ps.send('Page.enable');
        await ps.send('Emulation.setDeviceMetricsOverride', {
          width,
          height,
          deviceScaleFactor: isMobile ? 2 : 1,
          mobile: isMobile,
        });
        if (isMobile) {
          await ps.send('Emulation.setTouchEmulationEnabled', {enabled: true, maxTouchPoints: 5});
        }
        await ps.send('Page.navigate', {url: `${origin}/?sid=${label}`});
        await ps.waitFor(
          `window.__t9 && document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"]') && document.querySelector('#pane-topbar button[data-view-action="true"]')`,
          'initial Swarm feed & channel trigger hydrated',
          12_000,
        );
        ps.bootNonce = await ps.eval<string>('window.__t9.bootNonce');
        assert.ok(ps.bootNonce.startsWith(`${label}-`));
        return ps;
      };

      [mobile, desktop] = await Promise.all([
        openIsolated('mobile', 375, 812, true),
        openIsolated('desktop', 1440, 900, false),
      ]);
      await waitUntil(
        () => store.activeSids().join(',') === 'desktop,mobile',
        'two independent SSE streams (desktop & mobile)',
      );
      assert.notEqual(mobile.contextId, desktop.contextId);
    });

    after(async () => {
      for (const c of [...store.clients]) {
        try { c.res.destroy(); } catch { /* ignore */ }
      }
      store.clients.clear();
      browser?.close();
      try {
        await stopChromeAndCleanProfile(chrome, profileDir);
      } finally {
        if (server) await new Promise<void>((r) => server!.close(() => r()));
      }
    });

    it('propagates root posts mobile <-> desktop with optimistic dedup and preserves composer focus/draft, scrollTop & sibling DOM', async () => {
      // Unpin desktop feed by scrolling up, snapshot a visible sibling article ref, and focus omnibox with a draft.
      const before = await desktop.eval<{scrollTop: number; maxScroll: number; sibId: string}>(`(async () => {
        const sc = document.querySelector('.swarm-feed .imp-feed-scroll');
        const maxScroll = sc.scrollHeight - sc.clientHeight;
        sc.scrollTop = Math.max(0, Math.floor(maxScroll * 0.25));
        sc.dispatchEvent(new Event('scroll'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const sib = document.querySelector('.swarm-feed article.swarm-entry');
        window.__sibRef = sib;
        const wb = window.__t9.wb;
        wb.omnibox.focus(false);
        const inp = wb.omnibox.element.inputElement;
        inp.value = 'draft on desktop';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        return { scrollTop: sc.scrollTop, maxScroll, sibId: sib?.dataset.messageId ?? '' };
      })()`);
      assert.ok(before.maxScroll > 200, `expected scrollable desktop feed, maxScroll=${before.maxScroll}`);
      assert.ok(before.sibId, 'expected mounted sibling article');

      // Hold mobile's commit briefly to prove optimistic row renders once, then reconciles with 0 duplicates.
      let releaseCommit!: () => void;
      let hitGate!: () => void;
      const gateHit = new Promise<void>((r) => { hitGate = r; });
      const gateRelease = new Promise<void>((r) => { releaseCommit = r; });
      store.commitGate = (opId) => {
        if (opId === 'op-mob-root-1') {
          hitGate();
          return gateRelease;
        }
      };

      const sendPromise = mobile.eval(`
        window.__t9.wb.dispatcher.dispatch('swarm.message.send', {
          text: 'Hello from mobile',
          clientOpId: 'op-mob-root-1',
        }, { manifest: { capabilities: ['state.write'], writes: ['*'] } })
      `);
      await gateHit;
      await mobile.waitFor(
        `document.querySelectorAll('.swarm-feed article.swarm-entry[data-message-id="msg-op-mob-root-1"]').length === 1`,
        'optimistic mobile row mounted while commit in flight',
      );
      releaseCommit();
      store.commitGate = null;
      await sendPromise;

      // Mobile reconciles echo with strictly 1 entry containing 'Hello from mobile'.
      await mobile.waitFor(
        `(() => {
          const arts = [...document.querySelectorAll('.swarm-feed article.swarm-entry')].filter((a) => a.textContent.includes('Hello from mobile'));
          return arts.length === 1 && !arts[0].querySelector('[data-status="sending"]');
        })()`,
        'mobile optimistic row settled with 0 duplicates',
      );

      // Desktop receives the message while scrolled up: scrollTop, sibling DOM, omnibox focus & draft stay intact.
      await desktop.waitFor(
        `(() => {
          const f = document.querySelector('.swarm-feed imp-feed');
          return f && f.items.some((r) => r.message?.id === 'msg-op-mob-root-1');
        })()`,
        'desktop feed model receives mobile root post live',
      );
      await desktop.waitFrames(3);
      const preserved = await desktop.eval<{
        scrollTop: number;
        pinned: boolean;
        sameSib: boolean;
        focused: boolean;
        draft: string;
      }>(`(() => {
        const sc = document.querySelector('.swarm-feed .imp-feed-scroll');
        const f = document.querySelector('.swarm-feed imp-feed');
        const inp = window.__t9.wb.omnibox.element.inputElement;
        return {
          scrollTop: sc.scrollTop,
          pinned: f.pinned.peek(),
          sameSib: window.__sibRef.isConnected && document.querySelector('.swarm-feed article.swarm-entry[data-message-id="${before.sibId}"]') === window.__sibRef,
          focused: document.activeElement === inp,
          draft: inp.value,
        };
      })()`);
      assert.equal(preserved.pinned, false, 'desktop stays unpinned when scrolled up');
      assert.ok(
        Math.abs(preserved.scrollTop - before.scrollTop) <= 1,
        `desktop scrollTop drifted: before=${before.scrollTop} after=${preserved.scrollTop}`,
      );
      assert.equal(preserved.sameSib, true, 'sibling article DOM node preserved');
      assert.equal(preserved.focused, true, 'desktop omnibox kept focus');
      assert.equal(preserved.draft, 'draft on desktop', 'desktop omnibox kept draft');

      // Jump desktop to latest -> rendered once in DOM.
      await desktop.eval(`document.querySelector('.swarm-feed imp-feed').jumpToLatest()`);
      await desktop.waitFor(
        `[...document.querySelectorAll('.swarm-feed article.swarm-entry')].filter((a) => a.textContent.includes('Hello from mobile')).length === 1`,
        'desktop renders mobile root post once at bottom',
      );

      // Reverse direction: desktop -> mobile.
      await desktop.eval(`
        window.__t9.wb.dispatcher.dispatch('swarm.message.send', {
          text: 'Hello from desktop',
          clientOpId: 'op-desk-root-1',
        }, { manifest: { capabilities: ['state.write'], writes: ['*'] } })
      `);
      await mobile.waitFor(
        `[...document.querySelectorAll('.swarm-feed article.swarm-entry')].filter((a) => a.textContent.includes('Hello from desktop')).length === 1`,
        'mobile renders desktop root post live once',
      );
      await desktop.waitFor(
        `[...document.querySelectorAll('.swarm-feed article.swarm-entry')].filter((a) => a.textContent.includes('Hello from desktop')).length === 1`,
        'desktop renders own root post once (no duplicate)',
      );
      await Promise.all([mobile.assertNoReload(), desktop.assertNoReload()]);
    });

    it('syncs open threads & reply counts both ways, channel unreads/subscriptions with open drawer preserveDom, and active q= filter', async () => {
      // Open msg-root thread on both desktop (split pane) and mobile; keep desktop composer focused with draft.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-root' })`);
      await mobile.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-root' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-thread article.swarm-entry[data-message-id="msg-root"]')`,
        'desktop thread pane open on msg-root',
      );
      await mobile.waitFor(
        `document.querySelector('.swarm-thread article.swarm-entry[data-message-id="msg-root"]')`,
        'mobile thread pane open on msg-root',
      );
      await desktop.eval(`(() => {
        const wb = window.__t9.wb;
        wb.omnibox.focus(false);
        const inp = wb.omnibox.element.inputElement;
        inp.value = 'thread draft';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      })()`);

      // Mobile replies in msg-root -> desktop thread appends live + feed root reply count updates to 1.
      await mobile.eval(`
        window.__t9.wb.dispatcher.dispatch('swarm.message.send', {
          text: 'Mobile reply 1',
          replyTo: 'msg-root',
          clientOpId: 'op-mob-rep-1',
        }, { manifest: { capabilities: ['state.write'], writes: ['*'] } })
      `);
      await desktop.waitFor(
        `document.querySelector('.swarm-thread')?.textContent.includes('Mobile reply 1') && (document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"] .swarm-reply-bar')?.textContent ?? '').includes('1')`,
        'desktop thread & feed reply_count=1 update live from mobile reply',
      );
      const draftCheck = await desktop.eval<{focused: boolean; val: string; thread: string}>(`(() => {
        const inp = window.__t9.wb.omnibox.element.inputElement;
        return { focused: document.activeElement === inp, val: inp.value, thread: window.__t9.wb.params.peek().thread };
      })()`);
      assert.deepEqual(draftCheck, {focused: true, val: 'thread draft', thread: 'msg-root'});

      // Desktop replies -> mobile open thread appends live + desktop reply count updates to 2.
      await desktop.eval(`
        window.__t9.wb.dispatcher.dispatch('swarm.message.send', {
          text: 'Desktop reply 2',
          replyTo: 'msg-root',
          clientOpId: 'op-desk-rep-2',
        }, { manifest: { capabilities: ['state.write'], writes: ['*'] } })
      `);
      await mobile.waitFor(
        `[...document.querySelectorAll('.swarm-thread article.swarm-entry')].filter((a) => a.textContent.includes('Desktop reply 2')).length === 1`,
        'mobile open thread appends desktop reply live',
      );
      await desktop.waitFor(
        `(document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"] .swarm-reply-bar')?.textContent ?? '').includes('2')`,
        'desktop feed reply_count=2',
      );

      // Non-active channel unread (root + reply) + subscription edge + open drawer preserveDom.
      await mobile.eval(`
        window.__t9.commit('op-sub-ops', [
          { PutEdge: { src: 'human:alice', dst: 'node:channel:imp::ops', kind: 'subscribes' } },
        ])
      `);
      store.commit(
        'op-ops-unread-1',
        [],
        [
          {
            PutNode: {
              id: 'msg-ops-2',
              tags: ['message', 'channel:imp::ops'],
              owner: 'agent:worker1',
              body: {author: 'agent:worker1', channel: 'imp::ops', text: 'Ops alert 1', created_at: Date.now() + 1000},
            },
          },
          {
            PutNode: {
              id: 'msg-ops-2-r1',
              tags: ['message', 'channel:imp::ops'],
              owner: 'agent:worker1',
              body: {author: 'agent:worker1', channel: 'imp::ops', reply_to: 'msg-ops-2', text: 'Ops alert reply', created_at: Date.now() + 2000},
            },
          },
        ],
        'agent:worker1',
      );
      await desktop.waitFor(
        `document.querySelector('#pane-topbar button[data-view-action="true"]')?.dataset.indicatorCount === '2' && document.querySelector('#pane-topbar button[data-view-action="true"] [data-part="breadcrumb-indicator"]')?.hidden === false`,
        'desktop channel trigger shows 2 unreads in imp::ops',
      );
      await desktop.eval(`(() => {
        document.querySelector('#pane-topbar button[data-view-action="true"]').click();
      })()`);
      await desktop.waitFor(
        `document.querySelector('.swarm-channel-drawer[open]')`,
        'desktop channel drawer open',
      );
      await desktop.eval(`window.__drwRef = document.querySelector('.swarm-channel-drawer'); window.__opsRowRef = document.querySelector('.swarm-channel-drawer [data-channel="imp::ops"]');`);
      store.commit(
        'op-ops-unread-2',
        [],
        [
          {
            PutNode: {
              id: 'msg-ops-3',
              tags: ['message', 'channel:imp::ops'],
              owner: 'agent:worker1',
              body: {author: 'agent:worker1', channel: 'imp::ops', text: 'Ops alert 2', created_at: Date.now() + 3000},
            },
          },
        ],
        'agent:worker1',
      );
      await desktop.waitFor(
        `document.querySelector('.swarm-channel-drawer [data-channel="imp::ops"]')?.dataset.unread === '3'`,
        'open channel drawer updates imp::ops unread badge to 3 live',
      );
      const drawerPreserved = await desktop.eval<boolean>(
        `Boolean(document.querySelector('.swarm-channel-drawer[open]') === window.__drwRef && document.querySelector('.swarm-channel-drawer [data-channel="imp::ops"]') === window.__opsRowRef)`,
      );
      assert.equal(drawerPreserved, true, 'open channel drawer and row DOM preserved across live SSE');
      await desktop.eval(`document.querySelector('.swarm-channel-drawer .imp-drawer-close').click()`);
      await desktop.waitFor(`!document.querySelector('.swarm-channel-drawer[open]')`, 'drawer closed');

      // Active q= filter stays intact across remote matching & non-matching arrivals.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', q: 'alpha-token', thread: 'msg-root' })`);
      await desktop.waitFor(`window.__t9.wb.params.peek().q === 'alpha-token'`, 'filter active');
      await mobile.eval(`
        Promise.all([
          window.__t9.wb.dispatcher.dispatch('swarm.message.send', { text: 'beta-noise-msg', clientOpId: 'op-beta-1' }, { manifest: { capabilities: ['state.write'], writes: ['*'] } }),
          window.__t9.wb.dispatcher.dispatch('swarm.message.send', { text: 'alpha-token live hit', clientOpId: 'op-alpha-1' }, { manifest: { capabilities: ['state.write'], writes: ['*'] } }),
        ])
      `);
      await desktop.waitFor(
        `(() => {
          const txt = document.querySelector('.swarm-feed')?.textContent ?? '';
          return txt.includes('alpha-token live hit') && !txt.includes('beta-noise-msg') && window.__t9.wb.params.peek().q === 'alpha-token';
        })()`,
        'desktop preserves active q= filter and renders only matching live message',
      );
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', q: '', thread: 'msg-root' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"]')`,
        'desktop filter cleared',
      );
      await Promise.all([mobile.assertNoReload(), desktop.assertNoReload()]);
    });

    it('syncs reactions (in-place focus preservation, cross-session toggle-off, custom catalog), edits, and deletes (incl. open thread root & last channel message)', async () => {
      // Mobile closes thread so msg-root is visible in feed and reacts 👍 via quick bar.
      await mobile.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' })`);
      await mobile.waitFor(
        `document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"] .swarm-rx-trigger')`,
        'mobile msg-root reaction trigger visible',
      );
      await mobile.eval(`document.querySelector('.swarm-feed article.swarm-entry[data-message-id="msg-root"] .swarm-rx-trigger').click()`);
      await mobile.waitFor(`document.querySelector('.swarm-rx-bar [data-reaction-key="👍"]')`, 'mobile quick bar open');
      await mobile.eval(`document.querySelector('.swarm-rx-bar [data-reaction-key="👍"]').click()`);

      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]')?.getAttribute('aria-pressed') === 'true' && document.querySelector('.swarm-thread article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]')`,
        'desktop feed & open thread show mobile 👍 reaction live',
      );

      // Focus desktop's 👍 chip; second reactor increments count 1 -> 2 preserving exact DOM button & focus.
      await desktop.eval(`(() => {
        const c = document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]');
        c.focus();
        window.__rxChipRef = c;
      })()`);
      store.commit(
        'op-rx-w1-add',
        [],
        [{
          TablePut: {
            table: 'message_reactions',
            pk: 'msg-root|agent:worker1|👍',
            values: {
              id: 'msg-root|agent:worker1|👍',
              message_id: 'msg-root',
              actor: 'agent:worker1',
              reaction_key: '👍',
              label: '',
              image_url: '',
              source: 'local',
              external_id: '',
              created_at: Date.now(),
            },
            silent: false,
          },
        }],
        'agent:worker1',
      );
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"] .swarm-rx-count')?.textContent === '2'`,
        'desktop 👍 count increments to 2 live',
      );
      const chipPreserved = await desktop.eval<{same: boolean; focused: boolean}>(`(() => {
        const c = document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]');
        return { same: c === window.__rxChipRef, focused: document.activeElement === c };
      })()`);
      assert.deepEqual(chipPreserved, {same: true, focused: true}, 'reaction chip identity & focus preserved');

      // Custom reaction_catalog row (with silent:true forced to emit) + custom reaction propagate live.
      await mobile.eval(`
        window.__t9.commit('op-rx-cat-1', [
          {
            TablePut: {
              table: 'reaction_catalog',
              pk: { Text: 'acme|custom:acme:shipit' },
              values: {
                id: { Text: 'acme|custom:acme:shipit' },
                provider: { Text: 'acme' },
                reaction_key: { Text: 'custom:acme:shipit' },
                shortcode: { Text: ':shipit:' },
                label: { Text: 'Ship it' },
                image_url: { Text: '/api/blobs/shipit.svg' },
                category: { Text: 'Custom' },
                keywords: { Text: 'ship' },
                quick_rank: { Int: 0 },
                sort_order: { Int: 1 },
                updated_at: { Int: Date.now() },
              },
              silent: true,
            },
          },
          {
            TablePut: {
              table: 'message_reactions',
              pk: { Text: 'msg-root|agent:worker1|custom:acme:shipit' },
              values: {
                id: { Text: 'msg-root|agent:worker1|custom:acme:shipit' },
                message_id: { Text: 'msg-root' },
                actor: { Text: 'agent:worker1' },
                reaction_key: { Text: 'custom:acme:shipit' },
                label: { Text: '' },
                image_url: { Text: '' },
                source: { Text: 'local' },
                external_id: { Text: '' },
                created_at: { Int: Date.now() + 10 },
              },
              silent: false,
            },
          },
        ])
      `);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="custom:acme:shipit"] img')?.getAttribute('src') === '/api/blobs/shipit.svg'`,
        'desktop renders custom catalog reaction live',
      );

      // Capture visual proof of synced desktop (1440x900) & mobile (375x812) with reactions, thread & unread badge.
      await desktop.saveShot('desktop_1440x900_synced');
      await mobile.saveShot('mobile_375x812_synced');

      // Remove worker1's 👍, then desktop toggles off alice's 👍 -> mobile removes chip (no stuck optimistic override).
      store.commit(
        'op-rx-w1-del',
        [],
        [{TableDelete: {table: 'message_reactions', pk: 'msg-root|agent:worker1|👍', silent: false}}],
        'agent:worker1',
      );
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]')?.dataset.count === '1'`,
        'desktop 👍 count drops to 1',
      );
      await desktop.eval(`document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]').click()`);
      await mobile.waitFor(
        `!document.querySelector('.swarm-feed article[data-message-id="msg-root"] .swarm-rx-chip[data-reaction-key="👍"]')`,
        'mobile removes 👍 toggled off from desktop',
      );

      // Message edit & delete propagate mobile -> desktop without reload.
      await mobile.eval(`
        window.__t9.commit('op-edit-mob-1', [
          { PatchNode: { id: 'msg-op-mob-root-1', patch: { text: 'Hello from mobile (edited)', body: 'Hello from mobile (edited)', edited: true } } },
        ])
      `);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-op-mob-root-1"]')?.textContent.includes('Hello from mobile (edited)')`,
        'desktop updates edited message live',
      );
      await mobile.eval(`
        window.__t9.commit('op-del-mob-1', [{ DeleteNode: { id: 'msg-op-mob-root-1' } }])
      `);
      await desktop.waitFor(
        `!document.querySelector('.swarm-feed article[data-message-id="msg-op-mob-root-1"]')`,
        'desktop removes deleted message live',
      );

      // Deleting the root of desktop's currently open thread closes/unmounts it cleanly via
      // workbench.shell's notifyThreadRemoved (or clears feed.items if still mounted), and
      // navigating a mounted swarm.thread onto a deleted root clears stale feed.items & shows empty state.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-ephem-root' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-thread article[data-message-id="msg-ephem-root"]')`,
        'desktop opened msg-ephem-root',
      );
      await mobile.eval(`window.__t9.commit('op-del-ephem', [{ DeleteNode: { id: 'msg-ephem-root' } }])`);
      await desktop.waitFor(
        `(() => {
          const tf = document.querySelector('.swarm-thread imp-feed');
          const closed = window.__t9.wb.params.peek().thread === ''
            && (!tf || (Boolean(tf.closest('.swarm-thread')?.hidden) && tf.items.length === 0));
          const cleared = Boolean(tf && tf.hidden && tf.items.length === 0);
          return (closed || cleared)
            && !document.querySelector('.swarm-thread article[data-message-id="msg-ephem-root"]')
            && !document.querySelector('.swarm-feed article[data-message-id="msg-ephem-root"]');
        })()`,
        'desktop closes/clears open thread when its root is deleted remotely',
      );
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-root' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-thread article[data-message-id="msg-root"]')`,
        'desktop reopened msg-root before missing-thread transition',
      );
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-ephem-root' })`);
      await desktop.waitFor(
        `(() => {
          const tf = document.querySelector('.swarm-thread imp-feed');
          const st = document.querySelector('.swarm-thread .swarm-thread-state');
          return tf && tf.hidden && tf.items.length === 0 && st && !st.hidden && !document.querySelector('.swarm-thread article');
        })()`,
        'mounted swarm.thread clears stale feed.items on missing/deleted thread root',
      );

      // Deleting the last message in a channel clears feed.items cleanly.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::solo', thread: '' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-solo-1"]')`,
        'desktop viewing imp::solo',
      );
      await mobile.eval(`window.__t9.commit('op-del-solo', [{ DeleteNode: { id: 'msg-solo-1' } }])`);
      await desktop.waitFor(
        `(() => {
          const f = document.querySelector('.swarm-feed imp-feed');
          return f && f.hidden && f.items.length === 0 && !document.querySelector('.swarm-feed article[data-message-id="msg-solo-1"]');
        })()`,
        'desktop clears stale feed.items when last channel message is deleted remotely',
      );
      await Promise.all([mobile.assertNoReload(), desktop.assertNoReload()]);
    });

    it('syncs task create/edge-assign/update/review/delete and goal create/update/delete live across Agents detail & omnibox', async () => {
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'agents', agent: 'worker1', channel: '', thread: '' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-agent-detail') && !document.querySelector('.swarm-agent-detail').hidden`,
        'desktop agent detail open for worker1',
      );

      // Create task-101 (unassigned first) + goal-50 from mobile, then assign task-101 strictly via outgoing edge to agent:worker1.
      await mobile.eval(`
        window.__t9.commit('op-task-create', [
          {
            PutNode: {
              id: 'task-101',
              tags: ['task', 'status:in_progress'],
              body: { title: 'Sync task alpha', status: 'in_progress', updated_at_ms: Date.now() },
            },
          },
          {
            PutNode: {
              id: 'goal-50',
              tags: ['goal', 'status:active'],
              body: { title: 'Live Goal Alpha', status: 'active', updated_at_ms: Date.now() },
            },
          },
        ])
      `);
      await mobile.eval(`
        window.__t9.commit('op-task-assign-edge', [
          { PutEdge: { src: 'task-101', dst: 'agent:worker1', kind: 'assigned_to' } },
        ])
      `);
      await desktop.waitFor(
        `document.querySelector('.swarm-agent-detail')?.textContent.includes('Sync task alpha')`,
        'desktop agent detail reflects edge-assigned task-101 live',
      );

      // Move task-101 to in_review (review_by agent:worker1), then record approval review + update goal-50 to shipped.
      await mobile.eval(`
        window.__t9.commit('op-task-review-req', [
          {
            PatchNode: {
              id: 'task-101',
              patch: { title: 'Sync task alpha v2', status: 'in_review', owner: 'agent:lead', updated_at_ms: Date.now() + 10 },
            },
          },
          { DeleteEdge: { src: 'task-101', dst: 'agent:worker1', kind: 'assigned_to' } },
          { PutEdge: { src: 'task-101', dst: 'agent:worker1', kind: 'review_by' } },
          {
            PatchNode: {
              id: 'goal-50',
              patch: { status: 'shipped', updated_at_ms: Date.now() + 10 },
            },
          },
        ])
      `);
      await desktop.waitFor(
        `document.querySelector('.swarm-agent-detail')?.textContent.includes('Sync task alpha v2')`,
        'desktop agent detail shows updated in_review task-101 live',
      );

      await mobile.eval(`
        window.__t9.commit('op-task-approve', [
          {
            PutNode: {
              id: 'rev-101',
              tags: ['review'],
              body: { task_id: 'task-101', reviewer: 'agent:worker1', author: 'agent:worker1', verdict: 'approve', comment: 'LGTM', created_at: Date.now() + 20 },
            },
          },
          { PutEdge: { src: 'agent:worker1', dst: 'node:task-101', kind: 'approves' } },
        ])
      `);
      await desktop.waitFor(
        `/approv/i.test(document.querySelector('.swarm-agent-detail')?.textContent ?? '')`,
        'desktop agent detail reflects task review approval live',
      );

      // Check live goal-50 (shipped) & task-101 (in_review) in desktop omnibox popup (via leading `?` search trigger).
      const queryOmnibox = async (q: string): Promise<{open: boolean; text: string; providerIds: string[]}> => {
        await desktop.eval(`(async () => {
          const el = window.__t9.wb.omnibox.element;
          el.openAndFocus();
          el.value = ${JSON.stringify(q)};
          const inp = el.inputElement;
          if (inp && typeof inp.setSelectionRange === 'function') inp.setSelectionRange(inp.value.length, inp.value.length);
          inp?.dispatchEvent(new Event('input', { bubbles: true }));
          await new Promise((r) => setTimeout(r, 120));
        })()`);
        await desktop.waitFrames(3);
        return desktop.eval<{open: boolean; text: string; providerIds: string[]}>(`(async () => {
          const el = window.__t9.wb.omnibox.element;
          const open = Boolean(el.popupOpen);
          const text = open
            ? [...document.querySelectorAll('.imp-omnibox-popup [role="option"]')].map((e) => e.textContent).join(' | ')
            : '';
          const prov = el.providers.find((p) => p.id === 'swarm.omnibox.store');
          const ac = new AbortController();
          const items = prov ? await prov.query({ trigger: '?', query: '', target: null, signal: ac.signal }) : [];
          return { open, text, providerIds: items.map((i) => i.id + ':' + (i.badge ?? '')) };
        })()`);
      };
      const goalPopup = await queryOmnibox('?goal-50');
      assert.ok(
        goalPopup.open && goalPopup.text.includes('Live Goal Alpha') && goalPopup.text.includes('shipped'),
        `expected shipped goal-50 in omnibox popup, got: ${JSON.stringify(goalPopup)}`,
      );
      assert.ok(
        goalPopup.providerIds.includes('swarm.store:task-101:in_review'),
        `expected task-101:in_review in swarm.omnibox.store, got: ${JSON.stringify(goalPopup.providerIds)}`,
      );

      // Delete task-101, rev-101, and goal-50 from mobile -> desktop removes them live.
      await mobile.eval(`
        window.__t9.commit('op-task-goal-del', [
          { DeleteNode: { id: 'task-101' } },
          { DeleteNode: { id: 'rev-101' } },
          { DeleteNode: { id: 'goal-50' } },
        ])
      `);
      await desktop.waitFor(
        `!document.querySelector('.swarm-agent-detail')?.textContent.includes('Sync task alpha v2')`,
        'desktop agent detail removes deleted task-101 live',
      );
      const goalAfterDel = await queryOmnibox('?goal-50');
      assert.equal(goalAfterDel.text.includes('Live Goal Alpha'), false, `deleted goal-50 must vanish from omnibox popup, got: ${JSON.stringify(goalAfterDel)}`);
      assert.equal(goalAfterDel.providerIds.some((x) => x.startsWith('swarm.store:goal-50:')), false, 'deleted goal-50 removed from provider');
      assert.equal(goalAfterDel.providerIds.some((x) => x.startsWith('swarm.store:task-101:')), false, 'deleted task-101 removed from provider');
      await desktop.eval(`(() => {
        const el = window.__t9.wb.omnibox.element;
        el.value = '';
        el.inputElement?.dispatchEvent(new Event('input', { bubbles: true }));
        el.closeModal?.();
      })()`);
      await Promise.all([mobile.assertNoReload(), desktop.assertNoReload()]);
    });

    it('reconciles missed cross-session writes after visibilitychange, pageshow (bfcache), and dropped SSE reconnect without reload', async () => {
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: 'msg-root' })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-op-desk-root-1"]') && document.querySelector('.swarm-thread article[data-message-id="msg-root"]')`,
        'desktop back on chat with msg-root thread open',
      );

      // 1. Half-open/frozen SSE while tab is hidden -> visibilitychange(visible) triggers workbench.refresh resync.
      store.freezeSid('desktop', true);
      await desktop.eval(`window.__t9.setVisibility('hidden')`);
      await mobile.eval(`
        window.__t9.commit('op-hidden-gap', [
          { PutNode: { id: 'msg-missed-vis', tags: ['message'], body: { author: 'human:alice', text: 'Missed while hidden', created_at: Date.now() + 5000 } } },
          { PutNode: { id: 'msg-missed-rep', tags: ['message'], body: { author: 'human:alice', reply_to: 'msg-root', text: 'Missed thread reply', created_at: Date.now() + 5100 } } },
          { PutEdge: { src: 'msg-missed-rep', kind: 'replies_to', dst: 'node:msg-root' } },
          { DeleteNode: { id: 'msg-op-desk-root-1' } },
          { PutNode: { id: 'goal-51', tags: ['goal', 'status:active'], body: { title: 'Missed Goal Beta', status: 'active' } } },
        ])
      `);
      await new Promise((r) => setTimeout(r, 150));
      assert.equal(
        await desktop.eval<boolean>(`Boolean(document.querySelector('.swarm-feed article[data-message-id="msg-missed-vis"]'))`),
        false,
        'frozen SSE must not deliver event before resume',
      );

      store.freezeSid('desktop', false);
      await desktop.eval(`window.__t9.setVisibility('visible')`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-missed-vis"]') && document.querySelector('.swarm-thread')?.textContent.includes('Missed thread reply') && !document.querySelector('.swarm-feed article[data-message-id="msg-op-desk-root-1"]')`,
        'desktop reconciles missed post, thread reply, and delete on visibilitychange resume',
      );
      // The omnibox store provider serves its cached non-empty query slice immediately while
      // its post-resync POST /api/read settles independently of GET /api/feed.
      const hasMissedGoal = await desktop.eval<boolean>(`(async () => {
        const dl = Date.now() + 8000;
        while (Date.now() < dl) {
          const prov = window.__t9.wb.omnibox.element.providers.find((p) => p.id === 'swarm.omnibox.store');
          const items = prov ? await prov.query({ trigger: '?', query: '', target: null, signal: new AbortController().signal }) : [];
          if (items.some((i) => i.id === 'swarm.store:goal-51' && i.label === 'Missed Goal Beta' && i.badge === 'active')) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        return false;
      })()`);
      assert.equal(hasMissedGoal, true, 'desktop reconciles missed goal-51 on visibilitychange resume');

      // 2. pageshow(persisted: true) after cooldown reconciles a second frozen-SSE gap.
      await new Promise((r) => setTimeout(r, 1_100));
      store.freezeSid('desktop', true);
      await mobile.eval(`
        window.__t9.commit('op-bfcache-gap', [
          { PutNode: { id: 'msg-missed-bf', tags: ['message'], body: { author: 'human:alice', text: 'Missed during bfcache', created_at: Date.now() + 6000 } } },
        ])
      `);
      await new Promise((r) => setTimeout(r, 120));
      store.freezeSid('desktop', false);
      await desktop.eval(`window.__t9.firePageShow(true)`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-missed-bf"]')`,
        'desktop reconciles missed post on pageshow(persisted:true)',
      );

      // 3. Dropped SSE stream on mobile -> reconnect replays missed desktop write without reload.
      store.blockedSids.add('mobile');
      assert.ok(store.dropSid('mobile') >= 1, 'dropped active mobile SSE stream');
      await desktop.eval(`
        window.__t9.commit('op-drop-gap', [
          { PutNode: { id: 'msg-missed-drop', tags: ['message'], body: { author: 'human:alice', text: 'Missed during SSE drop', created_at: Date.now() + 7000 } } },
        ])
      `);
      await new Promise((r) => setTimeout(r, 300));
      store.blockedSids.delete('mobile');
      await mobile.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-missed-drop"]')`,
        'mobile reconciles missed desktop post after SSE reconnect',
        12_000,
      );

      // Verify zero horizontal overflow on both viewports, zero reloads, and zero runtime/console errors.
      for (const ps of [mobile, desktop]) {
        const overflow = await ps.eval<number>(
          `document.documentElement.scrollWidth - document.documentElement.clientWidth`,
        );
        assert.ok(overflow <= 0, `[${ps.label}] unexpected horizontal overflow: ${overflow}px`);
        await ps.assertNoReload();
      }
      assert.deepEqual(errors, [], `unexpected browser errors:\n${errors.join('\n')}`);
    });

    it('hydrates deep-linked old threads outside the 100-node window via /api/feed without flashing Thread not found (task-6453)', async () => {
      // Seed `channel:impromptu` normally, then insert historical `msg-ancient-*`, `msg-long-*`, and `msg-filler-*`
      // directly into `store` (no SSE push) so `workbench.refresh` on `desktop` only gets `msg-filler-6..105`
      // and has zero `msg-ancient-*` or `msg-long-*` nodes in memory before `/api/feed` hydration.
      const oldTs = Date.UTC(2026, 10, 1, 8, 0, 0);
      store.commit('op-ch-impromptu-6453', [], [{
        PutNode: {
          id: 'channel:impromptu',
          tags: ['channel', 'user_channel'],
          owner: 'human:alice',
          body: {name: 'impromptu', label: 'impromptu', description: 'Impromptu work', source: 'user', created_at: oldTs},
        },
      }], 'human:alice');

      const putRawNode = (id: string, tags: string[], owner: string, body: Record<string, unknown>, ts: number): void => {
        store.nodes.set(id, {id, tags, owner, body, version: 1, updated_at: ts});
      };
      const putRawEdge = (src: string, kind: string, dst: string, ts: number): void => {
        store.edges.set(`${src}\0${kind}\0${dst}`, {src, dst, kind, weight: 1, meta: {}, created_at: ts});
      };

      putRawNode('msg-ancient-root', ['message', 'channel:impromptu'], 'human:alice', {
        author: 'human:alice', channel: 'impromptu', text: 'Ancient root post outside 100-node window', created_at: oldTs + 10,
      }, oldTs + 10);
      putRawNode('msg-ancient-reply', ['message', 'channel:impromptu'], 'agent:worker1', {
        author: 'agent:worker1', channel: 'impromptu', reply_to: 'msg-ancient-root', text: 'Ancient reply target for deep-link', created_at: oldTs + 20,
      }, oldTs + 20);
      putRawEdge('msg-ancient-reply', 'reply_to', 'node:msg-ancient-root', oldTs + 20);

      // Also seed a >75-reply old thread outside the 100-node window so page 1 of /api/feed omits msg-long-r01.
      putRawNode('msg-long-root', ['message', 'channel:impromptu'], 'human:alice', {
        author: 'human:alice', channel: 'impromptu', text: 'Long old root outside 100-node window', created_at: oldTs + 100,
      }, oldTs + 100);
      for (let i = 1; i <= 80; i++) {
        const rid = `msg-long-r${String(i).padStart(2, '0')}`;
        putRawNode(rid, ['message', 'channel:impromptu'], 'agent:worker1', {
          author: 'agent:worker1', channel: 'impromptu', reply_to: 'msg-long-root', text: `Long reply #${i}`, created_at: oldTs + 100 + i,
        }, oldTs + 100 + i);
        putRawEdge(rid, 'reply_to', 'node:msg-long-root', oldTs + 100 + i);
      }

      const newBase = Date.UTC(2026, 11, 21, 10, 0, 0);
      for (let i = 1; i <= 105; i++) {
        putRawNode(`msg-filler-${i}`, ['message'], 'human:alice', {
          author: 'human:alice', text: `Newer filler #${i}`, created_at: newBase + i * 1_000,
        }, newBase + i * 1_000);
      }
      store.headSeq += 1;

      // Close thread & refresh desktop so its 100-node query window drops msg-ancient-root & msg-ancient-reply.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: '' })`);
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.refresh', { force: true })`);
      await desktop.waitFor(
        `document.querySelector('.swarm-feed article[data-message-id="msg-filler-105"]') && !document.querySelector('.swarm-feed article[data-message-id="msg-ancient-root"]')`,
        'desktop refreshed with 100-node window excluding ancient thread',
      );

      // Deep-link directly to the out-of-window reply ID (`msg-ancient-reply`) and watch for any missing-state flash.
      await desktop.eval(`(() => {
        const sc = document.querySelector('.swarm-thread imp-state-card');
        window.__t6453MissingSaw = false;
        const obs = new MutationObserver(() => {
          if (sc && !sc.hidden && sc.title === 'Thread not found') window.__t6453MissingSaw = true;
        });
        if (sc) obs.observe(sc, { attributes: true });
        window.__t6453Obs = obs;
        return window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'impromptu', thread: 'msg-ancient-reply' });
      })()`);

      await desktop.waitFor(
        `document.querySelector('.swarm-thread article[data-message-id="msg-ancient-root"]') && document.querySelector('.swarm-thread article[data-message-id="msg-ancient-reply"]')`,
        'deep-linked ancient root and reply render inside .swarm-thread',
      );
      const deepState = await desktop.eval<{sawMissing: boolean; cardHidden: boolean; text: string}>(`(() => {
        window.__t6453Obs?.disconnect();
        const pane = document.querySelector('.swarm-thread');
        const sc = pane?.querySelector('imp-state-card');
        return {
          sawMissing: Boolean(window.__t6453MissingSaw),
          cardHidden: Boolean(sc?.hidden),
          text: pane?.textContent ?? '',
        };
      })()`);
      assert.equal(deepState.sawMissing, false, 'must never flash "Thread not found." while hydrating deep link');
      assert.equal(deepState.cardHidden, true);
      assert.match(deepState.text, /Ancient root post outside 100-node window/);
      assert.match(deepState.text, /Ancient reply target for deep-link/);

      // Deep-linking to an older reply (`msg-long-r01`) in a >75-reply thread resolves to `msg-long-root`
      // even when page 1 of `/api/feed?thread_root_id=msg-long-r01&limit=75` returns only `r06..r80`.
      let releasePage2!: () => void;
      const page2Gate = new Promise<void>((r) => { releasePage2 = r; });
      store.feedCursorGate = () => page2Gate;
      try {
        await desktop.eval(`(() => {
          const sc = document.querySelector('.swarm-thread imp-state-card');
          window.__t6453LongMissingSaw = false;
          const obs = new MutationObserver(() => {
            if (sc && !sc.hidden && sc.title === 'Thread not found') window.__t6453LongMissingSaw = true;
          });
          if (sc) obs.observe(sc, { attributes: true });
          window.__t6453LongObs = obs;
          return window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'impromptu', thread: 'msg-long-r01' });
        })()`);
        await desktop.waitFor(
          `document.querySelector('.swarm-thread article[data-message-id="msg-long-r80"]') && document.querySelector('.swarm-thread imp-state-card')?.hidden === true`,
          'deep-linked >75-reply thread renders newest reply without Thread not found',
        );
        const page1State = await desktop.eval<{sawMissing: boolean; cardHidden: boolean; msgCount: number; firstMsgId: string; hasR01: boolean; sampleIds: string[]}>(`(() => {
          window.__t6453LongObs?.disconnect();
          const pane = document.querySelector('.swarm-thread');
          const sc = pane?.querySelector('imp-state-card');
          const feed = pane?.querySelector('imp-feed');
          const items = Array.isArray(feed?.items) ? feed.items : [];
          const msgItems = items.filter((it) => it?.kind === 'message');
          return {
            sawMissing: Boolean(window.__t6453LongMissingSaw),
            cardHidden: Boolean(sc?.hidden),
            msgCount: msgItems.length,
            firstMsgId: String(msgItems[0]?.message?.id ?? ''),
            hasR01: msgItems.some((it) => it?.message?.id === 'msg-long-r01'),
            sampleIds: msgItems.slice(0, 8).map((it) => String(it?.message?.id ?? '')),
          };
        })()`);
        assert.equal(page1State.sawMissing, false, 'must not flash "Thread not found" when reply is outside page 1');
        assert.equal(page1State.cardHidden, true);
        assert.equal(page1State.msgCount, 76, `page 1 renders root + 75 newest replies (got ${JSON.stringify(page1State)})`);
        assert.equal(page1State.firstMsgId, 'msg-long-root');
        assert.equal(page1State.hasR01, false, 'page 1 of limit=75 omits r01 while still rendering resolved root');
      } finally {
        releasePage2();
        store.feedCursorGate = null;
      }
      await desktop.eval(`(() => {
        const scroller = document.querySelector('.swarm-thread imp-scroll');
        if (scroller) scroller.scrollTop = 0;
      })()`);
      await desktop.waitFor(
        `document.querySelector('.swarm-thread article[data-message-id="msg-long-root"]')`,
        'deep-linked >75-reply thread renders resolved root when scrolled to top',
      );
      const longState = await desktop.eval<{text: string}>(`({ text: document.querySelector('.swarm-thread')?.textContent ?? '' })`);
      assert.match(longState.text, /Long old root outside 100-node window/);

      // True missing thread ID still shows "Thread not found" cleanly after /api/feed returns 404.
      await desktop.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: 'missing-thread-6453' })`);
      await desktop.waitFor(
        `(() => { const sc = document.querySelector('.swarm-thread imp-state-card'); return Boolean(sc && !sc.hidden && sc.title === 'Thread not found'); })()`,
        'missing thread ID renders Thread not found',
      );
      await desktop.assertNoReload();
      assert.deepEqual(errors, [], `unexpected browser errors:\n${errors.join('\n')}`);
    });

    it('backfills page 1 once when reloading in thread view with filter=unread and returning to main (task-fw-218303a447e2bf1a)', async () => {
      assert.ok(browser);
      const putRawNode = (id: string, tags: string[], owner: string, body: Record<string, unknown>, ts: number): void => {
        store.nodes.set(id, {id, tags, owner, body, version: 1, updated_at: ts});
      };
      const putRawEdge = (src: string, kind: string, dst: string, ts: number): void => {
        store.edges.set(`${src}\0${kind}\0${dst}`, {src, dst, kind, created_at: ts});
      };

      // Seed >75 `main` roots (with `before()`'s 28) so `/api/feed?channel=main&limit=75` returns `has_more: true`,
      // plus 105 `imp::ops` messages up to `readBase` so `main` roots stay outside the 100-node `StoreRead::Nodes` window.
      const t0 = Math.max(Date.now(), store.lastTs) + 60_000;
      for (let i = 1; i <= 60; i++) {
        const ts = t0 + i * 10;
        putRawNode(`msg-fw-pad-${i}`, ['message'], 'human:alice', {
          author: 'human:alice', text: `Older read main post #${i}`, created_at: ts,
        }, ts);
      }
      putRawNode('msg-fw-open', ['message'], 'human:alice', {
        author: 'human:alice', text: 'Open thread root outside window', created_at: t0 + 10_000,
      }, t0 + 10_000);
      putRawNode('msg-fw-mention', ['message'], 'human:alice', {
        author: 'human:alice', text: 'Mentioned thread root outside window', created_at: t0 + 11_000,
      }, t0 + 11_000);
      putRawNode('msg-fw-summary', ['message'], 'human:alice', {
        author: 'human:alice', text: 'Summary-only unread thread root', created_at: t0 + 12_000,
      }, t0 + 12_000);
      putRawNode('msg-fw-read', ['message'], 'human:alice', {
        author: 'human:alice', text: 'Already read old thread root', created_at: t0 + 13_000,
      }, t0 + 13_000);
      for (let i = 1; i <= 105; i++) {
        const ts = t0 + 15_000 + i * 10;
        putRawNode(`msg-fw-ops-pre-${i}`, ['message', 'channel:imp::ops'], 'agent:worker1', {
          author: 'agent:worker1', channel: 'imp::ops', text: `Pre ops #${i}`, created_at: ts,
        }, ts);
      }
      const readBase = t0 + 20_000;
      putRawNode('msg-fw-ops-anchor', ['message', 'channel:imp::ops'], 'agent:worker1', {
        author: 'agent:worker1', channel: 'imp::ops', text: 'Read baseline anchor', created_at: readBase,
      }, readBase);

      const sid = 'fwmob';
      const {browserContextId} = await browser.send<{browserContextId: string}>('Target.createBrowserContext');
      const {targetId} = await browser.send<{targetId: string}>('Target.createTarget', {
        url: 'about:blank',
        browserContextId,
      });
      const {sessionId} = await browser.send<{sessionId: string}>('Target.attachToTarget', {
        targetId,
        flatten: true,
      });
      const fw = new PageSession(sid, browser, sessionId, browserContextId, targetId);
      const mainCalls = () => store.channelFeedLog.filter((e) => e.sid === sid && e.channel === 'main');
      let releaseMainGate: (() => void) | null = null;

      try {
        await fw.send('Runtime.enable');
        await fw.send('Page.enable');
        await fw.send('Emulation.setDeviceMetricsOverride', {
          width: 443,
          height: 862,
          deviceScaleFactor: 2,
          mobile: true,
        });
        await fw.send('Emulation.setTouchEmulationEnabled', {enabled: true, maxTouchPoints: 5});

        // 1. Seed persisted read baseline at `readBase` on Settings (without populating `feed:ch:main` page cache).
        await fw.send('Page.navigate', {url: `${origin}/?sid=${sid}&init=${encodeURIComponent('?view=settings')}`});
        await fw.waitFor(`window.__t9 && window.__t9.wb.state.sync.peek().phase === 'live'`, 'fwmob settings live', 12_000);
        await fw.eval(`(async () => {
          const st = window.__t9.wb.state;
          await st.ready;
          const seed = { v: 1, sid: 'default', b: ${readBase}, bf: true, t: {} };
          st.local('persisted', 'widget:swarm.feed:swarm.thread.read', null).value = seed;
          st.local('persisted', 'widget:swarm.feed:swarm.channel.read', null).value = seed;
          await st.flushCheckpoint();
          await new Promise((r) => setTimeout(r, 100));
        })()`);
        assert.equal(mainCalls().length, 0, 'settings seed must not pre-fetch main feed');

        // 2. Insert unread activity pushed past the 100-node window by 105 `imp::ops` messages, leaving only
        //    1 read `main` root + 2 orphaned unread `@alice` replies inside the newest 100 nodes (no SSE push).
        putRawNode('msg-fw-unread-root', ['message'], 'agent:worker1', {
          author: 'agent:worker1', text: 'Unread root outside 100-node window', created_at: t0 + 21_000,
        }, t0 + 21_000);
        putRawNode('msg-fw-summary-r1', ['message', 'channel:main'], 'agent:worker1', {
          author: 'agent:worker1', channel: 'main', reply_to: 'msg-fw-summary', text: 'Earlier unread reply outside window', created_at: t0 + 22_000,
        }, t0 + 22_000);
        putRawEdge('msg-fw-summary-r1', 'replies_to', 'node:msg-fw-summary', t0 + 22_000);
        for (let i = 1; i <= 105; i++) {
          const ts = t0 + 30_000 + i * 10;
          putRawNode(`msg-fw-ops-post-${i}`, ['message', 'channel:imp::ops'], 'agent:worker1', {
            author: 'agent:worker1', channel: 'imp::ops', text: `Post ops #${i}`, created_at: ts,
          }, ts);
        }
        putRawNode('msg-fw-live-read', ['message'], 'human:alice', {
          author: 'human:alice', text: 'Recent read main root', created_at: t0 + 40_000,
        }, t0 + 40_000);
        putRawNode('msg-fw-open-r1', ['message', 'channel:main'], 'agent:worker1', {
          author: 'agent:worker1', channel: 'main', reply_to: 'msg-fw-open', text: '@alice Update in open thread', created_at: t0 + 41_000,
        }, t0 + 41_000);
        putRawEdge('msg-fw-open-r1', 'replies_to', 'node:msg-fw-open', t0 + 41_000);
        store.headSeq += 1;

        // 3. Reload directly into `/?thread=msg-fw-open&filter=unread` (matches hot-reload while in thread view)
        //    with `/api/feed?channel=main` gated and a MutationObserver watching for any premature empty-state flash.
        await fw.send('Page.addScriptToEvaluateOnNewDocument', {
          source: `(() => {
            window.__sawEmptyFilter = false;
            const check = () => {
              const sc = document.querySelector('.swarm-feed .swarm-feed-state');
              const t = sc ? (sc.title || sc.getAttribute('title') || '') : '';
              if (sc && !sc.hidden && t === 'No matching messages') {
                window.__sawEmptyFilter = true;
              }
            };
            new MutationObserver(check).observe(document, {
              subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ['hidden', 'title'],
            });
          })();`,
        });
        const mainGate = new Promise<void>((r) => { releaseMainGate = r; });
        store.channelFeedGate = (reqSid, ch) => (reqSid === sid && ch === 'main' ? mainGate : undefined);

        await fw.send('Page.navigate', {
          url: `${origin}/?sid=${sid}&init=${encodeURIComponent('?thread=msg-fw-open&filter=unread')}`,
        });
        await fw.waitFor(
          `window.__t9 && document.querySelector('.swarm-thread article[data-message-id="msg-fw-open"]') && document.querySelector('.swarm-thread article[data-message-id="msg-fw-open-r1"]')`,
          'reloaded thread view hydrated with msg-fw-open and reply',
          12_000,
        );
        // Deliver the orphaned @alice reply over the live SSE stream (attachSwarmLiveStream
        // replaced the boot-time 100-node StoreRead::Nodes query with SSE deltas + /api/feed).
        store.commit('op-fw-mention-r1', [], [
          { PutNode: { id: 'msg-fw-mention-r1', tags: ['message', 'channel:main'], body: { author: 'agent:worker1', channel: 'main', reply_to: 'msg-fw-mention', text: '@alice Follow-up is live', created_at: t0 + 42_000 } } },
          { PutEdge: { src: 'msg-fw-mention-r1', kind: 'replies_to', dst: 'node:msg-fw-mention' } },
        ], 'agent:worker1');

        // Return to `main` via the topbar `main` breadcrumb link (preserving `filter=unread`).
        await fw.eval(`(() => {
          const btn = [...document.querySelectorAll('#pane-topbar button.imp-wb-breadcrumb-link')]
            .find((el) => el.textContent?.trim() === 'main');
          if (!btn) throw new Error('main breadcrumb link missing');
          btn.click();
        })()`);
        await fw.waitFor(
          `window.__t9.wb.params.peek().thread === '' && window.__t9.wb.params.peek().filter === 'unread'`,
          'returned to main with filter=unread',
        );
        await fw.waitFrames(3);

        // Expect one-shot `/api/feed?channel=main&limit=75` backfill and zero premature empty-state flash.
        try {
          await waitUntil(() => mainCalls().length >= 1, 'initial /api/feed?channel=main backfill while filtered', 3_000);
        } catch (err) {
          const diag = await fw.eval(`(() => {
            const sc = document.querySelector('.swarm-feed .swarm-feed-state');
            const mb = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]');
            return {
              cardHidden: sc?.hidden,
              cardTitle: sc?.title || sc?.getAttribute('title'),
              cardDesc: sc?.description,
              mentionBadge: mb && !mb.hidden ? mb.textContent : '',
              mainCalls: ${mainCalls().length},
            };
          })()`);
          throw new Error(`${(err as Error).message}; diag=${JSON.stringify(diag)}`);
        }

        await fw.waitFor(
          `(() => { const b = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]'); return Boolean(b && !b.hidden && (b.textContent ?? '').trim() === '1'); })()`,
          'live orphaned @alice reply counted on main while page 1 is gated',
        );
        const whileGated = await fw.eval<{sawEmpty: boolean; cardHidden: boolean; mentionBadge: string}>(`(() => {
          const sc = document.querySelector('.swarm-feed .swarm-feed-state');
          const mb = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]');
          return {
            sawEmpty: Boolean(window.__sawEmptyFilter),
            cardHidden: Boolean(sc?.hidden),
            mentionBadge: mb && !mb.hidden ? (mb.querySelector('imp-icon[name="at-sign"]') ? '@' : 'no-icon:') + (mb.textContent ?? '') : '',
          };
        })()`);
        assert.equal(whileGated.sawEmpty, false, 'must not flash "No matching messages" while page 1 is loading');
        assert.equal(whileGated.cardHidden, true);
        assert.equal(whileGated.mentionBadge, '@1', 'orphaned live @alice reply remains counted while open thread is read');

        releaseMainGate?.();
        releaseMainGate = null;
        store.channelFeedGate = null;

        // Disjoint priority (task-414): msg-fw-mention holds only an unread @alice reply (mention bucket, @1),
        // while filter=unread matches the 2 roots in the plain-unread bucket (mail 2).
        const expectedIds = ['msg-fw-summary', 'msg-fw-unread-root'];
        const readFeedKeys = `(document.querySelector('.swarm-feed imp-feed')?.items ?? []).filter((r) => r.kind === 'message').map((r) => r.message.id)`;
        await fw.waitFor(
          `JSON.stringify(${readFeedKeys}) === ${JSON.stringify(JSON.stringify(expectedIds))}`,
          'backfilled unread main roots rendered under filter=unread',
        );
        await fw.waitFrames(3);

        const settled = await fw.eval<{
          sawEmpty: boolean;
          cardHidden: boolean;
          feedHidden: boolean;
          hasMore: boolean;
          mentionBadge: string;
          otherBadge: string;
          pressed: string | null;
        }>(`(async () => {
          const sc = document.querySelector('.swarm-feed .swarm-feed-state');
          const feed = document.querySelector('.swarm-feed imp-feed');
          const mb = document.querySelector('#pane-topbar [data-part="breadcrumb-mention-badge"]');
          const ob = document.querySelector('#pane-topbar [data-part="breadcrumb-badge"]');
          const cur = document.querySelector('#pane-topbar [data-part="breadcrumb-current"]');
          await feed?.onLoadOlder?.();
          return {
            sawEmpty: Boolean(window.__sawEmptyFilter),
            cardHidden: Boolean(sc?.hidden),
            feedHidden: Boolean(feed?.hidden),
            hasMore: Boolean(feed?.hasMore),
            mentionBadge: mb && !mb.hidden ? (mb.querySelector('imp-icon[name="at-sign"]') ? '@' : 'no-icon:') + (mb.textContent ?? '') : '',
            otherBadge: ob && !ob.hidden ? (ob.textContent ?? '') : '',
            pressed: cur?.getAttribute('aria-pressed') ?? null,
          };
        })()`);
        assert.equal(settled.sawEmpty, false, 'zero empty-state flash across backfill settle');
        assert.equal(settled.cardHidden, true);
        assert.equal(settled.feedHidden, false);
        assert.equal(settled.hasMore, false, 'backward load-more stays suppressed while filtered');
        assert.equal(settled.mentionBadge, '@1');
        assert.equal(settled.otherBadge, '2', 'summary-only thread + unread root remain unread (not passively marked read)');
        assert.equal(settled.pressed, 'true');
        assert.deepEqual(mainCalls(), [{sid, channel: 'main', beforeTs: null, limit: 75}]);

        // 4. 0-match query on a has_more=true channel shows calm empty state + Clear filter with 0 extra fetches.
        //    (Run before saveShot() so screenshot latency does not race background idle head revalidation.)
        await fw.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', q: 'zzz-no-match' })`);
        await fw.waitFor(
          `(() => { const sc = document.querySelector('.swarm-feed .swarm-feed-state'); return Boolean(sc && !sc.hidden && sc.title === 'No matching messages' && sc.querySelector('[data-action="reset-filter"]:not([hidden])')); })()`,
          '0-match filtered empty state with Clear filter button',
        );
        await fw.waitFrames(2);
        assert.equal(await fw.eval<boolean>(`Boolean(window.__sawEmptyFilter)`), true, 'empty-state observer detects real 0-match card');
        assert.equal(await fw.eval<boolean>(`Boolean(document.querySelector('.swarm-feed imp-feed')?.hasMore)`), false);
        assert.equal(mainCalls().length, 1, '0-match filter must not trigger runaway backward /api/feed paging');

        await fw.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', filter: 'unread', q: '' })`);
        await fw.waitFor(
          `JSON.stringify(${readFeedKeys}) === ${JSON.stringify(JSON.stringify(expectedIds))}`,
          'clearing q restores 3 unread main roots',
        );
        assert.equal(mainCalls().length, 1);

        await fw.saveShot('fw_218303a4_mobile_443x862_unread');
        await fw.send('Emulation.setDeviceMetricsOverride', {
          width: 1440,
          height: 900,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await fw.waitFrames(2);
        await fw.saveShot('fw_218303a4_desktop_1440x900_unread');
        await fw.send('Emulation.setDeviceMetricsOverride', {
          width: 443,
          height: 862,
          deviceScaleFactor: 2,
          mobile: true,
        });
        await fw.waitFrames(2);

        // 5. Channel switch round-trip (main -> imp::ops -> main) resets history scope and restores persisted filter=unread.
        await fw.eval(`window.__sawEmptyFilter = false;`);
        await fw.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::ops', thread: '' })`);
        await fw.waitFor(
          `window.__t9.wb.params.peek().channel === 'imp::ops' && (${readFeedKeys}).includes('msg-fw-ops-post-105') && Boolean(document.querySelector('.swarm-feed article[data-message-id^="msg-fw-ops-post-"]'))`,
          'switched to imp::ops',
        );
        await fw.eval(`window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: '', thread: '' })`);
        await fw.waitFor(
          `window.__t9.wb.params.peek().channel === '' && window.__t9.wb.params.peek().filter === 'unread' && JSON.stringify(${readFeedKeys}) === ${JSON.stringify(JSON.stringify(expectedIds))}`,
          'returned to main from imp::ops with persisted filter=unread and unread roots',
        );
        assert.equal(await fw.eval<boolean>(`Boolean(window.__sawEmptyFilter)`), false, 'no empty flash on channel-switch return');
        assert.equal(mainCalls().some((c) => c.beforeTs !== null), false, 'no cursor-paged fetches while filtered');

        // 6. Offline reload on `/?filter=unread` reads cached page 1 with 0 network `/api/feed` calls;
        //    uncached `imp::solo` with `filter=unread` shows `Channel not cached yet`.
        await fw.eval(`(async () => {
          await window.__t9.wb.state.flushCheckpoint();
          await new Promise((r) => setTimeout(r, 150));
        })()`);
        store.blockedSids.add(sid);
        const beforeOffline = store.channelFeedLog.filter((e) => e.sid === sid).length;
        await fw.send('Page.navigate', {
          url: `${origin}/?sid=${sid}&offline=1&init=${encodeURIComponent('?filter=unread')}`,
        });
        await fw.waitFor(
          `window.__t9 && JSON.stringify(${readFeedKeys}) === ${JSON.stringify(JSON.stringify(expectedIds))}`,
          'offline reload renders cached unread main roots under filter=unread',
          12_000,
        );
        assert.equal(await fw.eval<boolean>(`Boolean(window.__sawEmptyFilter)`), false, 'no empty flash on offline cached filtered reload');
        assert.equal(
          store.channelFeedLog.filter((e) => e.sid === sid).length,
          beforeOffline,
          'offline filtered reload must issue 0 network /api/feed calls',
        );
        await fw.send('Network.enable');
        await fw.send('Network.emulateNetworkConditions', {
          offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0,
        });
        await fw.eval(`(() => {
          window.__t9.wb.setOnline(false);
          window.dispatchEvent(new Event('offline'));
          return window.__t9.wb.dispatcher.dispatch('workbench.navigate', { view: 'chat', channel: 'imp::solo', filter: 'unread' });
        })()`);
        try {
          await fw.waitFor(
            `(() => { const sc = document.querySelector('.swarm-feed .swarm-feed-state'); return Boolean(sc && !sc.hidden && sc.kind === 'offline' && sc.title === 'Channel not cached yet'); })()`,
            'uncached offline filtered channel shows Channel not cached yet',
            4_000,
          );
        } catch (err) {
          const diag = await fw.eval(`(() => {
            const sc = document.querySelector('.swarm-feed .swarm-feed-state');
            const ld = document.querySelector('.swarm-feed .swarm-loading');
            return {
              phase: window.__t9.wb.state.sync.peek().phase,
              params: window.__t9.wb.params.peek(),
              cardHidden: sc?.hidden,
              cardKind: sc?.kind,
              cardTitle: sc?.title,
              loaderHidden: ld?.hidden,
              items: ${readFeedKeys},
            };
          })()`);
          throw new Error(`${(err as Error).message}; diag=${JSON.stringify(diag)}`);
        }
        assert.equal(
          store.channelFeedLog.filter((e) => e.sid === sid).length,
          beforeOffline,
          'uncached offline filtered channel must issue 0 network /api/feed calls',
        );
        assert.deepEqual(errors, [], `unexpected browser errors:\n${errors.join('\n')}`);
      } finally {
        releaseMainGate?.();
        store.channelFeedGate = null;
        store.blockedSids.delete(sid);
        await browser.send('Target.disposeBrowserContext', {browserContextId}).catch(() => undefined);
      }
    });
  },
);
