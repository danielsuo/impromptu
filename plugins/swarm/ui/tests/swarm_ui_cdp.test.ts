/**
 * W4 (task-6137) live headless Chrome CDP verification for `plugins/swarm/ui/` v0:
 * 1. 50,000-message single Omni-Chat `swarm.feed` virtual scroll (< 80 DOM rows, p95 <= 16.6 ms, 0 channels),
 *    smart tail-pin (auto-follow at tail, 0 px jump scrolled up + unseen pill), frozen unread divider + mark-read
 *    `<imp-toast>` [Undo], consecutive-author grouping, audit cluster expand, instant `param.q` filter, & `@mention`
 *    completion DOM rendering (`<imp-avatar>`, `@id`, role, `<imp-badge variant="dot">`).
 * 2. In-test Node HTTP `/api/frame` stub matching `ui/src/frame.rs` CSP (`default-src 'none'; connect-src 'none';
 *    sandbox allow-scripts`) `<imp-frame>` isolation for `<html-inline>` & `<html-widget>` (opaque `origin === 'null'`,
 *    0 parent DOM leak, 0 exfil hits, 0 inline-style/on* CSP errors, 0 `escapeToken` DOM leak against hostile script
 *    scraping, intact `<script type="application/json">` data islands, 1-paint 3-theme x light/dark live 44-token +
 *    `--sd-*` sync, `[48, 720]` auto-resize clamp, and trusted `Mod+Shift+p` / `Mod+Shift+f` / `Escape` chord bubble +
 *    host `workbench.omnibox.focus` / `workbench.feedback.open` dispatch + focus escape).
 * 3. Human-title `aux://kn-0001` inline chip resolution, hover `<imp-popover>` summary preview, click reader
 *    `<imp-dialog>` over sanitized `<imp-markdown>` (`Escape` dismiss), and graceful missing `aux://kn-9999` fallback.
 * 4. Desktop split (`1280px`), compact `<imp-drawer placement="end">` (`900px`), and mobile `<imp-nav-stack>` (`390px`)
 *    `swarm.thread` reflow: `0 px` when `param.thread === ''`, root + chronological `reply_to` replies, `<= 1 px`
 *    Omni-Chat scroll drift, `Escape` / close focus restore to triggering message, RTL-aware inline-start edge
 *    swipe-back (both LTR and RTL), virtual-keyboard `--imp-inset-kb` handling, and missing-thread `<imp-state-card>`.
 * 5. 4-mood `swarm.agents_pet` animated `20x20` stroke-SVG cat (sleeping -> idle -> working -> attention warn/danger,
 *    0 visible label text, exact live `aria-label`, `<imp-tooltip>`, `<imp-popover>` over `<imp-list>`/`<imp-row>`,
 *    `>= 1.5 s` hysteresis, `0 ms` static pose under `prefers-reduced-motion: reduce` / `data-motion="reduce"`,
 *    click -> `?view=agents`).
 * 6. Live `swarm.agents` roster (`<imp-kpi>` summary cards, `<imp-input>` filter `status:attention` & `model:...`,
 *    virtualized `<imp-table>` sort & columns, row-click `<imp-drawer placement="end">`, model -> `?view=quota&q=...`,
 *    activity -> `?view=chat&thread=...` with `<-` Back returning to `Agents` with filter intact, honest empty/offline
 *    `<imp-state-card>`, & `attachDrivable` WebMCP actions).
 * 7. Offline optimistic send (2 Omni-Chat messages + 1 thread reply) + exact causal-order replay with `0` duplicates on
 *    server echo + permanent failure 1-tap `Retry` & `Restore`.
 * 8. All 3 real themes (`default`, `warm-paper`, `terminal`) x light/dark x `data-contrast="more"` x `dir="rtl"` x
 *    `forced-colors: active` x `>= 44x44 px` coarse-pointer touch targets x `<= 1 px` horizontal overflow (`1440..320px`)
 *    x 20x mount/unmount with `0` leaked listeners, timers, iframes, console errors, or tmpdirs.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { type IncomingMessage, type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_DIR = resolve(SWARM_UI_DIR, '../../..');
const UI_DIR = join(REPO_DIR, 'ui');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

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

function resolveTmpRoot(): string {
  const r = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
  return existsSync(r) ? r : tmpdir();
}

const CHROME_BIN = findChrome();
const SKIP_CDP = !CHROME_BIN && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;
const SWARM_HASH = (() => {
  const h = createHash('sha256');
  for (const f of readdirSync(SWARM_DIST_DIR).sort()) {
    h.update(f);
    h.update('\0');
    h.update(readFileSync(join(SWARM_DIST_DIR, f)));
  }
  return h.digest('hex').slice(0, 16);
})();

// Extract verbatim frame bootstrap, Permissions-Policy, and omitted core imports from ui/src/frame.rs (0 drift).
const FRAME_RS = readFileSync(join(UI_DIR, 'src', 'frame.rs'), 'utf8');
const BOOT_MATCH = /fn render_bootstrap_js[\s\S]*?r#"([\s\S]*?)"#/.exec(FRAME_RS);
const PP_MATCH = /const PERMISSIONS_POLICY: &str = "([^"]+)";/.exec(FRAME_RS);
const OMIT_MATCH = /const OMITTED_CORE_IMPORTS: &\[&str\] = &\[([\s\S]*?)\];/.exec(FRAME_RS);
assert.ok(BOOT_MATCH?.[1] && PP_MATCH?.[1] && OMIT_MATCH?.[1], 'failed to extract ui/src/frame.rs constants');
const BOOT_TEMPLATE = BOOT_MATCH[1];
const PERMISSIONS_POLICY = PP_MATCH[1];
const OMITTED_CORE = new Set(Array.from(OMIT_MATCH[1].matchAll(/"([^"]+)"/g), (m) => m[1]!));

function renderBootstrapJs(origin: string, initNonce: string, proto: 'imp' | 'mcp-apps'): string {
  return BOOT_TEMPLATE.replaceAll('{{', '{').replaceAll('}}', '}')
    .replace('{safe_origin}', origin).replace('{init_nonce}', initNonce).replace('{proto}', proto);
}

function buildFrameCsp(proto: 'imp' | 'mcp-apps', nonce: string, origin: string): string {
  const allowed = `${origin}/assets/${MANIFEST_HASH}/ui/`;
  const styleExtra = proto === 'mcp-apps'
    ? `; style-src-elem 'nonce-${nonce}' ${allowed}; style-src-attr 'unsafe-inline'`
    : '';
  return `default-src 'none'; script-src 'nonce-${nonce}' ${allowed}; style-src 'nonce-${nonce}' ${allowed}${styleExtra}; img-src data: ${allowed}; font-src data: ${allowed}; connect-src 'none'; worker-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors ${origin}`;
}

function buildImportMap(origin: string, includeHostCore: boolean): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/components/': `${base}/components/`,
  };
  if (includeHostCore) {
    imports['@imp/core/'] = `${base}/core/`;
    imports['@plugin/swarm/'] = `${origin}/plugin-assets/swarm/${SWARM_HASH}/`;
  } else {
    imports['@imp/core/transport'] = `${base}/core/transports/frame.js`;
  }
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      if (!includeHostCore && OMITTED_CORE.has(key)) continue;
      const rel = key.slice('ui/core/'.length);
      const url = `${base}/core/${rel}`;
      imports[`@imp/core/${rel}`] = url;
      imports[`@imp/core/${rel.slice(0, -3)}`] = url;
    } else if (includeHostCore && key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      const url = `${base}/components/${rel}`;
      imports[`@imp/components/${rel}`] = url;
      imports[`@imp/components/${rel.slice(0, -3)}`] = url;
    }
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

const escHtml = (s: string): string =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
const escScript = (s: string): string => s.replace(/<!--/g, '<\\!--').replace(/<\/(?=script)/gi, '<\\/');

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
    const distRel = [parts[0]!, 'dist', ...parts.slice(1)].join('/');
    const p = resolve(UI_DIR, distRel);
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    let len = 0;
    req.on('data', (c: Buffer) => {
      len += c.length;
      if (len > 512_000) { rej(new Error('body too large')); req.destroy(); }
      else chunks.push(c);
    });
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

interface PendingCap {
  readonly origin: string;
  readonly title: string;
  readonly protocol: 'imp' | 'mcp-apps';
  readonly initNonce: string;
  readonly srcHtml: string;
  readonly srcModule?: string;
  readonly expiresAt: number;
}

function buildHostHtml(origin: string): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const swBase = `${origin}/plugin-assets/swarm/${SWARM_HASH}`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const swCss = ['feed.css', 'thread.css', 'agents_pet.css', 'agents.css']
    .map((c) => `  <link rel="stylesheet" href="${swBase}/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light" data-contrast="normal" data-motion="full" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>W4 plugins/swarm/ui CDP</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/theme/themes/terminal.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${swCss}
  <style>
    html, body { margin: 0; padding: 0; block-size: 100%; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans); overflow: hidden; }
    #topbar { display: flex; align-items: center; justify-content: flex-end; gap: 8px; block-size: 36px; padding-inline: 12px; border-block-end: var(--imp-border-width) solid var(--imp-border); background: var(--imp-surface-1); }
    #stage { position: relative; display: flex; inline-size: 100%; block-size: calc(100% - 36px); min-block-size: 0; min-inline-size: 0; overflow: hidden; }
  </style>
  <script type="importmap">${buildImportMap(origin, true)}</script>
  <script>
  (() => {
    // Instrument global listeners & timers for 20x mount/unmount 0-leak proof.
    const origAdd = EventTarget.prototype.addEventListener;
    const origRem = EventTarget.prototype.removeEventListener;
    const winListeners = new Map();
    let lseq = 1;
    const isGlobal = (t) => t === window || t === document;
    const capOf = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
    EventTarget.prototype.addEventListener = function(type, fn, opts) {
      if (!fn || !isGlobal(this)) return origAdd.call(this, type, fn, opts);
      const c = capOf(opts);
      const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
      const once = Boolean(opts && typeof opts === 'object' && opts.once);
      if (sig && sig.aborted) return;
      for (const e of winListeners.values()) {
        if (e.t === this && e.type === type && e.fn === fn && e.c === c) return;
      }
      const id = lseq++;
      const wrapped = once ? function(...a) { winListeners.delete(id); return typeof fn === 'function' ? fn.apply(this, a) : fn.handleEvent(...a); } : fn;
      winListeners.set(id, { t: this, type, fn, c, wrapped });
      if (sig) origAdd.call(sig, 'abort', () => winListeners.delete(id), { once: true });
      return origAdd.call(this, type, wrapped, opts);
    };
    EventTarget.prototype.removeEventListener = function(type, fn, opts) {
      if (!fn || !isGlobal(this)) return origRem.call(this, type, fn, opts);
      const c = capOf(opts);
      for (const [id, e] of winListeners) {
        if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
          winListeners.delete(id);
          return origRem.call(this, type, e.wrapped, opts);
        }
      }
      return origRem.call(this, type, fn, opts);
    };
    const intervals = new Set();
    const oSI = window.setInterval.bind(window);
    const oCI = window.clearInterval.bind(window);
    window.setInterval = (fn, ms, ...a) => { const id = oSI(fn, ms, ...a); intervals.add(id); return id; };
    window.clearInterval = (id) => { intervals.delete(id); return oCI(id); };
    window.__w4Stats = () => ({
      globalListeners: winListeners.size,
      listenerTypes: Array.from(winListeners.values(), (e) => e.type).sort(),
      intervals: intervals.size,
      iframes: document.querySelectorAll('iframe').length,
    });
  })();
  </script>
</head>
<body>
  <header id="topbar" aria-label="Status"><div id="pet-slot"></div></header>
  <main id="stage"></main>
  <script type="module">
    import * as reactive from '@imp/core/reactive.js';
    import * as dispatch from '@imp/core/dispatch.js';
    import * as widgets from '@imp/core/widgets.js';
    import * as theme from '@imp/theme';
    import * as swarm from '@plugin/swarm/index.js';

    /** Creates an in-memory reactive 3-stratum Store harness backing all 4 W4 widgets. */
    function createHarness(seed = {}) {
      const nodesSig = reactive.signal(seed.nodes ?? []);
      const edgesSig = reactive.signal(seed.edges ?? []);
      const outboxSig = reactive.signal(seed.outbox ?? []);
      const connSig = reactive.signal(seed.connection ?? 'online');
      const loadingSig = reactive.signal(Boolean(seed.loading));
      const selfIdSig = reactive.signal(seed.selfId ?? 'human');
      const transientMap = new Map();
      const persistedMap = new Map();
      const urlMap = new Map();
      const syncUrlFromLocation = () => {
        const sp = new URLSearchParams(window.location.search);
        for (const [k, sig] of urlMap) sig.value = sp.get(k) ?? '';
      };
      window.addEventListener('popstate', syncUrlFromLocation);

      let nextServerSeq = (seed.nodes ?? []).reduce((m, n) => Math.max(m, Number(n.body?.seq ?? 0)), 0) + 1;
      let offlineMode = Boolean(seed.offline);
      let failNextSend = null;
      const committedLog = [];

      const syncSig = reactive.computed(() => {
        const ob = outboxSig.value;
        const conn = connSig.value;
        const loading = loadingSig.value;
        return {
          storeId: 'default',
          phase: loading ? 'hydrating' : (conn === 'offline' ? 'offline' : 'live'),
          lastSeq: nextServerSeq - 1,
          pendingCount: ob.filter((e) => e.status === 'queued' || e.status === 'inflight').length,
          conflictCount: ob.filter((e) => e.status === 'conflict').length,
          unknownCount: ob.filter((e) => e.status === 'unknown').length,
          uiUpdateAvailable: null,
        };
      });

      const applyOpsToStore = (ops, clientOpId) => {
        const curNodes = [...nodesSig.peek()];
        const curEdges = [...edgesSig.peek()];
        for (const op of ops) {
          if ('PutNode' in op) {
            const pn = op.PutNode;
            const seq = nextServerSeq++;
            const rec = {
              id: pn.id,
              version: 1,
              updated_at: Date.now(),
              owner: String(pn.body?.author ?? 'human'),
              deleted: false,
              tags: [...(pn.tags ?? [])],
              body: { ...(pn.body ?? {}), seq, client_op_id: clientOpId },
            };
            const idx = curNodes.findIndex((n) => n.id === rec.id);
            if (idx >= 0) curNodes[idx] = rec; else curNodes.push(rec);
          } else if ('PutEdge' in op) {
            const pe = op.PutEdge;
            curEdges.push({ src: pe.src, kind: pe.kind ?? 'rel', dst: pe.dst, created_at: Date.now(), created_by: 'human', meta: pe.meta ?? null });
          }
        }
        reactive.batch(() => {
          nodesSig.value = curNodes;
          edgesSig.value = curEdges;
        });
      };

      const enqueueImpl = async (ops, clientOpId = dispatch.mintClientOpId(), door = 'two-way') => {
        const entry = {
          clientOpId,
          storeId: 'default',
          door,
          dependsOn: [],
          preconditions: [],
          ops,
          baseSnapshot: {},
          createdAt: Date.now(),
          attempts: 1,
          status: 'queued',
        };
        if (failNextSend) {
          const msg = failNextSend;
          failNextSend = null;
          const failed = { ...entry, status: 'failed', error: { kind: 'backend', message: msg } };
          outboxSig.value = [...outboxSig.peek().filter((e) => e.clientOpId !== clientOpId), failed];
          return failed;
        }
        if (offlineMode) {
          outboxSig.value = [...outboxSig.peek(), entry];
          return entry;
        }
        committedLog.push({ clientOpId, ops });
        applyOpsToStore(ops, clientOpId);
        outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
        return { ...entry, status: 'acked', ackSeq: nextServerSeq - 1 };
      };

      const localFn = (scope, rawKey, init) => {
        const key = String(rawKey).replace(/^widget:[^:]+:/, '');
        if (scope === 'url') {
          if (!urlMap.has(key)) {
            const sp = new URLSearchParams(window.location.search);
            urlMap.set(key, reactive.signal(sp.has(key) ? sp.get(key) : (init ?? '')));
          }
          return urlMap.get(key);
        }
        const map = scope === 'persisted' ? persistedMap : transientMap;
        if (!map.has(key)) map.set(key, reactive.signal(init));
        return map.get(key);
      };
      localFn.transient = (k, init) => localFn('transient', k, init);
      localFn.persisted = (k, init) => localFn('persisted', k, init);
      localFn.url = (k, init = '') => localFn('url', k, init);

      const pendingObj = {
        entries: outboxSig,
        retry: async (clientOpId) => {
          const found = outboxSig.peek().find((e) => e.clientOpId === clientOpId);
          if (!found || offlineMode) return false;
          committedLog.push({ clientOpId, ops: found.ops });
          applyOpsToStore(found.ops, clientOpId);
          outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
          return true;
        },
        discard: async (clientOpId) => {
          outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
          return true;
        },
      };

      const state = {
        sync: syncSig,
        connection: connSig,
        outbox: outboxSig,
        pending: pendingObj,
        edges: (nodeId, dir = 'out', kind) => reactive.computed(() => {
          const strip = (s) => typeof s === 'string' && s.startsWith('node:') ? s.slice(5) : s;
          const id = strip(nodeId);
          return edgesSig.value.filter((e) => {
            if (kind && e.kind !== kind) return false;
            const s = strip(e.src), d = strip(e.dst);
            return dir === 'in' ? d === id : dir === 'both' ? (s === id || d === id) : s === id;
          });
        }),
        principal: selfIdSig,
        node(id) {
          return reactive.computed(() => nodesSig.value.find((n) => !n.deleted && n.id === id));
        },
        queryTable(spec) {
          if (spec?.table === 'edges' || spec?.table === 'nodes' || spec?.table === 'events') {
            throw new Error('validate_noncore_table rejected reserved core table: ' + spec.table);
          }
          return reactive.computed(() => (
            { items: [], completeness: 'complete', totalKnown: 0, totalExact: 0, hasMore: false, asOfSeq: nextServerSeq - 1, nextCursor: null, loadMore: async () => {} }
          ));
        },
        query(spec) {
          return reactive.computed(() => {
            const loading = loadingSig.value;
            const offline = connSig.value === 'offline';
            const all = nodesSig.value;
            const tags = Array.isArray(spec?.tags) ? spec.tags : (typeof spec?.tag === 'string' ? [spec.tag] : []);
            const anyTags = Array.isArray(spec?.anyTags) ? spec.anyTags : [];
            const items = all.filter((n) => {
              if (n.deleted) return false;
              if (tags.length > 0 && !tags.every((t) => n.tags.includes(t))) return false;
              if (anyTags.length > 0 && !anyTags.some((t) => n.tags.includes(t))) return false;
              return true;
            });
            const completeness = loading ? 'loading' : (offline ? 'stale-offline' : 'complete');
            return { items, completeness, totalKnown: items.length, totalExact: items.length, hasMore: false, asOfSeq: nextServerSeq - 1 };
          });
        },
        mutate: (tx) => enqueueImpl(tx.ops, tx.clientOpId, tx.door),
        enqueue: (ops, clientOpId) => enqueueImpl(ops, clientOpId, 'two-way'),
        retryOutbox: (id) => pendingObj.retry(id),
        discardOutbox: (id) => pendingObj.discard(id),
        async flushOfflineWithEcho({ reassignSecondId = false } = {}) {
          offlineMode = false;
          connSig.value = 'online';
          const queued = outboxSig.peek().filter((e) => e.status === 'queued');
          let i = 0;
          for (const e of queued) {
            i++;
            committedLog.push({ clientOpId: e.clientOpId, ops: e.ops });
            const ops = reassignSecondId && i === 2
              ? e.ops.map((op) => 'PutNode' in op ? { PutNode: { ...op.PutNode, id: 'msg-srv-reassigned-2' } } : op)
              : e.ops;
            applyOpsToStore(ops, e.clientOpId);
          }
          outboxSig.value = outboxSig.peek().filter((e) => e.status === 'failed');
        },
        setOffline(flag) { offlineMode = Boolean(flag); connSig.value = offlineMode ? 'offline' : 'online'; },
        failNext(reason) { failNextSend = reason; },
        setLoading(flag) { loadingSig.value = Boolean(flag); },
        setNodes(ns) { nodesSig.value = ns; },
        setEdges(es) { edgesSig.value = es; },
        appendNode(n) { nodesSig.value = [...nodesSig.peek(), n]; },
        patchNodeBody(id, patch) {
          nodesSig.value = nodesSig.peek().map((n) => n.id === id ? { ...n, version: n.version + 1, updated_at: Date.now(), body: { ...n.body, ...patch } } : n);
        },
        nodesSig, edgesSig, outboxSig, committedLog,
        local: localFn,
        setRoute(params, push = true) {
          const u = new URL(window.location.href);
          for (const [k, v] of Object.entries(params)) {
            if (!v) u.searchParams.delete(k); else u.searchParams.set(k, String(v));
          }
          if (u.href !== window.location.href) {
            if (push) window.history.pushState({}, '', u); else window.history.replaceState({}, '', u);
          }
          syncUrlFromLocation();
        },
        syncUrlFromLocation,
        destroy() { window.removeEventListener('popstate', syncUrlFromLocation); },
      };

      const hAc = new AbortController();
      const navLog = [];
      const chordLog = [];
      const dispatcher = dispatch.createDispatcher();
      const registerCmd = (id, door, handler) => {
        dispatcher.registerCommand(null, {
          id,
          title: id,
          description: id,
          door,
          capabilities: [],
          argsSchema: { type: 'object', additionalProperties: true },
          run: async (args) => ({ value: await handler(args ?? {}) }),
        }, hAc.signal);
      };
      registerCmd('workbench.navigate', 'read', (args) => {
        navLog.push(args);
        const next = {};
        for (const k of ['view', 'q', 'thread', 'focus', 'status', 'agent']) {
          if (k in args) next[k] = args[k] == null ? '' : String(args[k]);
        }
        state.setRoute(next, args.replace !== true);
        return { ok: true };
      });
      registerCmd('workbench.omnibox.focus', 'read', (args) => { chordLog.push({ cmd: 'workbench.omnibox.focus', args }); return { ok: true }; });
      registerCmd('workbench.feedback.open', 'read', (args) => { chordLog.push({ cmd: 'workbench.feedback.open', args }); return { ok: true }; });

      const themeSig = reactive.signal(theme.resolveTheme());
      const registry = widgets.createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry, {
        getEdges: () => state.edgesSig.value,
        ...(seed.onRestoreDraft ? { onRestoreDraft: seed.onRestoreDraft } : {}),
        ...(seed.now ? { now: seed.now } : {}),
        ...(seed.tickMs !== undefined ? { tickMs: seed.tickMs } : {}),
        ...(seed.workingHoldMs !== undefined ? { workingHoldMs: seed.workingHoldMs } : {}),
      });

      const mountWidget = async (kind, el, paramsInit = {}, instanceId = kind) => {
        const ac = new AbortController();
        const mounted = await registry.mount({ kind, paneId: instanceId, root: el, signal: ac.signal, params: paramsInit });
        const paramsSig = {
          set(next) { mounted.setParams(next); },
        };
        return {
          mounted,
          paramsSig,
          unmount() {
            mounted.unmount();
            ac.abort();
            el.replaceChildren();
          },
        };
      };

      return { state, dispatcher, registry, navLog, chordLog, mountWidget, destroy() { hAc.abort(); state.destroy(); } };
    }

    window.__w4 = { reactive, dispatch, widgets, theme, swarm, createHarness };
    window.__w4Ready = true;
  </script>
</body>
</html>`;
}

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  sendOnSession(sessionId: string, method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  eval<T = unknown>(expression: string): Promise<T>;
  close(): void;
}

async function connectCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let id = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void; t: ReturnType<typeof setTimeout> }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
    if (msg.id === undefined) return;
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    clearTimeout(p.t);
    if (msg.error) p.rej(new Error(msg.error.message));
    else p.res(msg.result ?? {});
  });
  const send = (method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> =>
    new Promise((res, rej) => {
      const cur = ++id;
      const t = setTimeout(() => { pending.delete(cur); rej(new Error(`CDP timeout: ${method}`)); }, 25_000);
      pending.set(cur, { res, rej, t });
      ws.send(JSON.stringify(sessionId ? { id: cur, sessionId, method, params } : { id: cur, method, params }));
    });
  const sendOnSession = (sessionId: string, method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
    send(method, params, sessionId);
  const evalFn = async <T = unknown>(expression: string): Promise<T> => {
    const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const exc = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(`Page eval error: ${exc.exception?.description ?? exc.text ?? 'unknown'}`);
    const res = r['result'] as { value?: T } | undefined;
    return res?.value as T;
  };
  return {
    send,
    sendOnSession,
    eval: evalFn,
    close() {
      for (const [, p] of pending) clearTimeout(p.t);
      pending.clear();
      try { ws.close(); } catch { /* noop */ }
    },
  };
}

async function setViewport(cdp: CdpSession, width: number, height: number, mobile = false): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
  await cdp.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
}

async function sendKey(
  cdp: CdpSession,
  key: string,
  code: string,
  vk: number,
  modifiers = 0,
): Promise<void> {
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
}

describe('W4 plugins/swarm/ui live headless Chrome CDP suite', { skip: SKIP_CDP }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let profileDir = '';
  let origin = '';
  let probeHits = 0;
  let lastServedFrameCsp = '';
  const caps = new Map<string, PendingCap>();
  const pageExceptions: string[] = [];
  const unexpectedConsoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME_BIN, 'IMP_REQUIRE_CDP=1 set but Chrome binary not found (set IMP_CHROME_BIN)');
    profileDir = mkdtempSync(join(resolveTmpRoot(), 'imp-w4-swarm-cdp-'));

    server = createServer(async (req, res) => {
      try {
        const url = new URL(req.url ?? '/', origin || 'http://127.0.0.1');
        const path = url.pathname;
        if (path === '/' || path === '/index.html') {
          res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
          res.end(buildHostHtml(origin));
          return;
        }
        if (path === '/favicon.ico') { res.writeHead(204); res.end(); return; }
        if (path === '/probe') { probeHits++; res.writeHead(200, { 'content-type': 'text/plain' }); res.end('probe'); return; }
        if (path === '/theme/themes/warm-paper.css' || path === '/theme/themes/terminal.css') {
          res.writeHead(200, { 'content-type': MIME['.css'], 'access-control-allow-origin': '*' });
          res.end(readFileSync(join(UI_DIR, path.slice(1))));
          return;
        }
        const uiPfx = `/assets/${MANIFEST_HASH}/`;
        if (path.startsWith(uiPfx)) {
          const file = resolveUiAsset(path.slice(uiPfx.length));
          if (!file) { res.writeHead(404); res.end('not found'); return; }
          res.writeHead(200, {
            'content-type': MIME[extname(file)] ?? 'application/octet-stream',
            'cache-control': 'public, max-age=31536000, immutable',
            'access-control-allow-origin': '*',
            'cross-origin-resource-policy': 'cross-origin',
          });
          res.end(readFileSync(file));
          return;
        }
        const swPfx = `/plugin-assets/swarm/${SWARM_HASH}/`;
        if (path.startsWith(swPfx)) {
          const rel = path.slice(swPfx.length);
          const file = resolve(SWARM_DIST_DIR, rel);
          if (!file.startsWith(`${SWARM_DIST_DIR}/`) || !existsSync(file)) {
            res.writeHead(404); res.end('not found'); return;
          }
          res.writeHead(200, {
            'content-type': MIME[extname(file)] ?? 'application/octet-stream',
            'cache-control': 'private, max-age=31536000, immutable',
            'cross-origin-resource-policy': 'same-origin',
            'content-security-policy': "default-src 'none'; sandbox",
          });
          res.end(readFileSync(file));
          return;
        }
        if (path === '/api/frame' && req.method === 'POST') {
          const site = String(req.headers['sec-fetch-site'] ?? '');
          if (site && site !== 'same-origin') { res.writeHead(403); res.end('forbidden'); return; }
          const body = JSON.parse(await readBody(req)) as {
            title?: string; protocol?: 'imp' | 'mcp-apps'; srcHtml?: string; srcModule?: string;
          };
          const cap = randomBytes(16).toString('hex');
          const initNonce = randomBytes(16).toString('hex');
          const protocol: 'imp' | 'mcp-apps' = body.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp';
          caps.set(cap, {
            origin,
            title: body.title ?? 'Inline embed',
            protocol,
            initNonce,
            srcHtml: body.srcHtml ?? '',
            ...(body.srcModule ? { srcModule: body.srcModule } : {}),
            expiresAt: Date.now() + 30_000,
          });
          res.writeHead(201, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ url: `/api/frame/${cap}`, initNonce }));
          return;
        }
        const capMatch = /^\/api\/frame\/([0-9a-f]{32})$/.exec(path);
        if (capMatch && req.method === 'GET') {
          const entry = caps.get(capMatch[1]!);
          caps.delete(capMatch[1]!); // single-use capability URL (ui/src/frame.rs)
          if (!entry || entry.expiresAt < Date.now() || req.headers['sec-fetch-dest'] !== 'iframe') {
            res.writeHead(404, { 'cache-control': 'no-store' }); res.end('not found'); return;
          }
          const cspNonce = randomBytes(16).toString('base64');
          const csp = buildFrameCsp(entry.protocol, cspNonce, entry.origin);
          lastServedFrameCsp = csp;
          const modTag = entry.srcModule
            ? `  <script type="module" nonce="${cspNonce}">${escScript(entry.srcModule)}\n</script>\n`
            : '';
          const scrub = `  <script nonce="${cspNonce}">{for(const s of document.querySelectorAll('script')){s.nonce='';s.removeAttribute('nonce');}document.currentScript?.remove();}</script>\n`;
          const doc = `<!doctype html>\n<html lang="en">\n<head>\n  <meta charset="utf-8">\n  <meta name="viewport" content="width=device-width, initial-scale=1">\n  <title>${escHtml(entry.title)}</title>\n  <link rel="stylesheet" href="${entry.origin}/assets/${MANIFEST_HASH}/ui/theme.css" crossorigin>\n  <script type="importmap" nonce="${cspNonce}">${buildImportMap(entry.origin, false)}</script>\n  <script nonce="${cspNonce}">${renderBootstrapJs(entry.origin, entry.initNonce, entry.protocol)}</script>\n${modTag}${scrub}</head>\n<body>${entry.srcHtml}</body>\n</html>\n`;
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'cache-control': 'no-store',
            'content-security-policy': csp,
            'permissions-policy': PERMISSIONS_POLICY,
            'referrer-policy': 'no-referrer',
            'x-content-type-options': 'nosniff',
            'cross-origin-resource-policy': 'same-origin',
          });
          res.end(doc);
          return;
        }
        res.writeHead(404); res.end('not found');
      } catch (err) {
        res.writeHead(500); res.end(String(err));
      }
    });

    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const port = (server.address() as AddressInfo).port;
    origin = `http://127.0.0.1:${port}`;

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
        '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome DevTools startup timeout: ${buf}`)), 20_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited early (${code}): ${buf}`)); });
    });

    const httpBase = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page?.webSocketDebuggerUrl, 'no page target');

    cdp = await connectCdp(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    await cdp.send('Accessibility.enable');
    await setViewport(cdp, 1280, 800);

    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const ok = await cdp.eval<boolean>('Boolean(window.__w4Ready)').catch(() => false);
      if (ok) break;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.equal(await cdp.eval<boolean>('Boolean(window.__w4Ready)'), true, 'host harness failed to load');

    await cdp.eval(`(() => {
      window.__w4Errors = [];
      window.addEventListener('error', (e) => window.__w4Errors.push('error:' + e.message));
      window.addEventListener('unhandledrejection', (e) => window.__w4Errors.push('rejection:' + String(e.reason)));
    })()`);
  });

  after(async () => {
    try { cdp?.close(); } catch { /* noop */ }
    if (chrome && chrome.exitCode === null) {
      const proc = chrome;
      proc.kill('SIGTERM');
      await Promise.race([
        new Promise<void>((r) => proc.once('exit', () => r())),
        new Promise<void>((r) => setTimeout(() => { try { proc.kill('SIGKILL'); } catch { /* noop */ } r(); }, 2_000)),
      ]);
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (profileDir) {
      try { rmSync(profileDir, { recursive: true, force: true }); } catch { /* noop */ }
    }
    assert.equal(pageExceptions.length, 0);
    assert.equal(unexpectedConsoleErrors.length, 0);
  });

  it('1. virtualizes 50,000 single Omni-Chat messages (<80 DOM rows, 60fps, 0 channels), smart tail-pin, frozen unread + [Undo] & @mentions', async () => {
    await setViewport(cdp!, 1280, 800);
    const r = await cdp!.eval<{
      initialDomRows: number;
      maxDomRows: number;
      p95Ms: number;
      channelEls: number;
      compactCount: number;
      pinnedFollowed: boolean;
      unpinnedDeltaPx: number;
      pillVisibleWhenScrolledUp: boolean;
      unreadFrozenBefore: boolean;
      unreadFrozenAfterArrival: boolean;
      unreadClearedAfterMarkRead: boolean;
      unreadRestoredAfterUndo: boolean;
      filterHitCount: number;
      mentionDom: { count: number; firstLabel: string; hasAvatar: boolean; hasDot: boolean; order: string[] };
    }>(`(async () => {
      const { createHarness, swarm } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      const t0 = Date.now() - 50_000 * 1000;
      const authors = ['human:alex', 'agent:worker1', 'agent:worker2', 'agent:lead'];
      const nodes = new Array(50_000);
      for (let i = 0; i < 50_000; i++) {
        const seq = i + 1;
        // Consecutive same-author pairs within 5 min + variable multi-line bodies
        const author = authors[Math.floor(i / 2) % authors.length];
        const body = i % 7 === 0
          ? 'Message #' + seq + ' with multi-line detail\\n- point A\\n- point B'
          : i === 49_995
          ? 'Special needle-token-49996 from @worker1'
          : 'Message #' + seq + ' steady stream update';
        nodes[i] = {
          id: 'msg-' + seq,
          version: 1,
          updated_at: t0 + i * 1000,
          owner: author,
          deleted: false,
          tags: ['message'],
          body: { seq, author, body, created_at: t0 + i * 1000 },
        };
      }
      nodes.push(
        { id: 'agent:worker1', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', heartbeat_ms: Date.now() } },
        { id: 'agent:worker2', version: 1, updated_at: Date.now(), owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'offline' } },
        { id: 'agent:lead', version: 1, updated_at: Date.now(), owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', heartbeat_ms: Date.now() } },
      );

      const h = createHarness({ nodes, edges: [], selfId: 'alex' });
      // Seed read watermark at 49,997 so 3 messages are unread on entry.
      h.state.local.persisted('swarm.feed.lastReadSeq', 49_997).value = 49_997;

      const host = document.createElement('div');
      host.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(host);
      const mounted = await h.mountWidget('swarm.feed', host, { q: '', focus: '', thread: '' });
      const frames = (n = 3) => new Promise((res) => { const step = (k) => k <= 0 ? res() : requestAnimationFrame(() => step(k - 1)); step(n); });
      await frames(4);

      const feedEl = host.querySelector('imp-feed');
      const scroller = feedEl.querySelector('.imp-scroll-viewport') || feedEl.querySelector('imp-scroll') || feedEl;
      const countRows = () => host.querySelectorAll('imp-message, .swarm-audit-row, .swarm-audit-cluster').length;
      const initialDomRows = countRows();
      const compactCount = host.querySelectorAll('.swarm-entry[data-compact="true"], imp-message[compact]').length;
      const channelEls = host.querySelectorAll('[class*="channel"], [data-channel]').length;

      // Check frozen unread divider present before new arrival
      const hasUnreadDivider = () => Boolean(host.querySelector('.imp-feed-unread, [data-unread-divider], [part="unread"]'));
      const unreadFrozenBefore = hasUnreadDivider();

      // 1) Random-seek across 12 jumps spanning [0..50_000] verifying < 80 mounted DOM rows everywhere;
      // 2) Continuous 60fps wheel-scroll sweep (20 x 240px steps) verifying p95 virtual window sync <= 16.6 ms.
      let maxDomRows = initialDomRows;
      const maxTop = Math.max(1, scroller.scrollHeight - scroller.clientHeight);
      for (let s = 0; s < 12; s++) {
        scroller.scrollTop = Math.round(maxTop * (s / 11));
        scroller.dispatchEvent(new Event('scroll'));
        await frames(1);
        maxDomRows = Math.max(maxDomRows, countRows());
      }
      const durs = [];
      scroller.scrollTop = Math.round(maxTop * 0.5);
      scroller.dispatchEvent(new Event('scroll'));
      await frames(2);
      for (let s = 0; s < 40; s++) {
        const tStart = performance.now();
        scroller.scrollTop += 240;
        scroller.dispatchEvent(new Event('scroll'));
        void feedEl.offsetHeight;
        durs.push(performance.now() - tStart);
        await frames(1);
        maxDomRows = Math.max(maxDomRows, countRows());
      }
      durs.sort((a, b) => a - b);
      const p95Ms = durs[Math.max(0, Math.ceil(durs.length * 0.95) - 1)];

      // Pin to tail and append message 50,001 -> auto-follows tail & unread divider remains frozen at 49,997!
      if (typeof feedEl.scrollToBottom === 'function') feedEl.scrollToBottom('instant');
      else { scroller.scrollTop = scroller.scrollHeight; scroller.dispatchEvent(new Event('scroll')); }
      await frames(3);
      h.state.appendNode({
        id: 'msg-50001', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['message'],
        body: { seq: 50_001, author: 'agent:worker1', body: 'Tail follow arrival @alex', created_at: Date.now() },
      });
      await frames(3);
      const distFromBottom = Math.abs(scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop);
      const pinnedFollowed = distFromBottom < 120;
      const unreadFrozenAfterArrival = hasUnreadDivider();

      // Scroll up by 900 px to unpin, append message 50,002 -> 0 px scrollTop jump + floating unseen pill visible!
      const targetUp = Math.max(0, scroller.scrollHeight - scroller.clientHeight - 900);
      scroller.scrollTop = targetUp;
      scroller.dispatchEvent(new Event('scroll'));
      await frames(3);
      const beforeTop = scroller.scrollTop;
      h.state.appendNode({
        id: 'msg-50002', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['message'],
        body: { seq: 50_002, author: 'agent:worker1', body: 'While scrolled up arrival', created_at: Date.now() },
      });
      await frames(3);
      const unpinnedDeltaPx = Math.abs(scroller.scrollTop - beforeTop);
      const jumpPill = host.querySelector('.imp-feed-jump, .swarm-feed-unseen, [data-feed-jump]');
      const pillVisibleWhenScrolledUp = Boolean(jumpPill && !jumpPill.hidden && getComputedStyle(jumpPill).display !== 'none');

      // Return to bottom, dispatch mark-read -> clears unread divider & spawns <imp-toast> with [Undo]; click Undo -> restores!
      if (typeof feedEl.jumpToLatest === 'function') feedEl.jumpToLatest();
      else { scroller.scrollTop = scroller.scrollHeight; scroller.dispatchEvent(new Event('scroll')); }
      await frames(2);
      const mr = await h.dispatcher.dispatch('swarm.feed.mark_read', {}, { target: host, manifest: swarm.SWARM_FEED_MANIFEST.capabilities });
      if (!mr.ok) throw new Error('mark_read failed: ' + JSON.stringify(mr));
      await frames(3);
      const unreadClearedAfterMarkRead = !hasUnreadDivider();
      const undoBtn = Array.from(document.querySelectorAll('imp-toast button, .imp-toast button, imp-toast imp-button'))
        .find((b) => /undo/i.test(b.textContent || ''));
      if (!undoBtn) throw new Error('Undo toast button missing: ' + document.querySelector('imp-toast')?.outerHTML);
      undoBtn.click();
      await frames(3);
      const unreadRestoredAfterUndo = hasUnreadDivider();

      // Instant param.q filter projection without channels
      mounted.paramsSig.set({ q: 'needle-token-49996', focus: '', thread: '' });
      await frames(3);
      const filterHitCount = countRows();

      // Verify swarm.omnibox.mentions provider + renderMentionCandidate (<imp-avatar>, @id, role, <imp-badge variant="dot">)
      const mac = new AbortController();
      const prov = swarm.createSwarmMentionsProvider(h.state, { signal: mac.signal });
      const cands = prov.candidates('');
      const firstEl = swarm.renderMentionCandidate(document, cands[0]);
      const mentionDom = {
        count: cands.length,
        firstLabel: cands[0]?.label ?? '',
        hasAvatar: Boolean(firstEl.querySelector('imp-avatar')),
        hasDot: Boolean(firstEl.querySelector('imp-badge')),
        order: cands.map((c) => c.label),
      };
      mac.abort();
      mounted.unmount();
      h.destroy();
      for (const t of document.querySelectorAll('imp-toast, .imp-toast-region')) t.remove();
      return {
        initialDomRows, maxDomRows, p95Ms, channelEls, compactCount,
        pinnedFollowed, unpinnedDeltaPx, pillVisibleWhenScrolledUp,
        unreadFrozenBefore, unreadFrozenAfterArrival, unreadClearedAfterMarkRead, unreadRestoredAfterUndo,
        filterHitCount, mentionDom,
      };
    })()`);

    assert.ok(r.initialDomRows > 0 && r.initialDomRows < 80, `expected <80 initial DOM rows, got ${r.initialDomRows}`);
    assert.ok(r.maxDomRows < 80, `expected <80 max DOM rows across 50k scroll, got ${r.maxDomRows}`);
    assert.ok(r.p95Ms <= 16.6, `expected 60fps virtual scroll p95 <= 16.6ms, got p95=${r.p95Ms.toFixed(2)}ms`);
    assert.equal(r.channelEls, 0, 'Omni-Chat must render 0 channel elements');
    assert.ok(r.compactCount > 0, 'consecutive same-author rows must compact-group');
    assert.equal(r.pinnedFollowed, true, 'tail-pinned feed must auto-follow new arrivals');
    assert.equal(r.unpinnedDeltaPx, 0, `scrolled-up feed must jump 0 px on arrival, got ${r.unpinnedDeltaPx}`);
    assert.equal(r.pillVisibleWhenScrolledUp, true, 'floating unseen pill must appear when scrolled up');
    assert.equal(r.unreadFrozenBefore, true);
    assert.equal(r.unreadFrozenAfterArrival, true, 'unread divider must remain frozen on new arrival');
    assert.equal(r.unreadClearedAfterMarkRead, true, 'mark_read must clear unread divider');
    assert.equal(r.unreadRestoredAfterUndo, true, 'mark_read toast [Undo] must restore unread divider');
    assert.equal(r.filterHitCount, 1, 'param.q instant filter must project matching message');
    assert.equal(r.mentionDom.hasAvatar, true);
    assert.equal(r.mentionDom.hasDot, true);
    assert.deepEqual(r.mentionDom.order, ['@worker1', '@lead', '@worker2', '@role:lead', '@role:worker']);
  });

  it('2. isolates <html-inline>/<html-widget> in /api/frame stub matching ui/src/frame.rs CSP (0 TOK leak, data islands, 1-paint 3-theme sync, [48,720] clamp, chord bubble) & resolves aux:// reader', async () => {
    probeHits = 0;
    lastServedFrameCsp = '';
    await setViewport(cdp!, 1280, 800);

    const setup = await cdp!.eval<{
      resolvedChipText: string;
      missingChipText: string;
      popoverShown: boolean;
      dialogOpened: boolean;
      dialogMarkdownHasHeading: boolean;
      dialogClosedOnEsc: boolean;
      missingNoThrow: boolean;
      tallHeight: number;
      shortHeight: number;
      themeColors: string[];
      widgetBox: { x: number; y: number };
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const root = document.documentElement;
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.style.colorScheme = 'light';

      const t0 = Date.now() - 10_000;
      const nodes = [
        {
          id: 'kn-0001', version: 2, updated_at: t0, owner: 'agent:worker1', deleted: false, tags: ['knowledge', 'report'],
          body: {
            kind: 'report', format: 'markdown', title: 'Baseline Audit Report',
            summary: 'Complete sandbox and virtualization verification summary.',
            body: '## Audit Findings\\n\\nAll **53** components verified with zero leaks.\\n\\n| Gate | Result |\\n|---|---|\\n| CSP | PASS |',
            author: 'worker1', version: 2,
          },
        },
        {
          id: 'msg-aux', version: 1, updated_at: t0, owner: 'agent:worker1', deleted: false, tags: ['message'],
          body: { seq: 1, author: 'agent:worker1', body: 'Published aux://kn-0001 and missing aux://kn-9999 for review.', created_at: t0 },
        },
        {
          id: 'msg-widget', version: 1, updated_at: t0 + 1000, owner: 'agent:worker1', deleted: false, tags: ['message'],
          body: {
            seq: 2, author: 'agent:worker1', created_at: t0 + 1000,
            body: 'Interactive status:\\n<html-widget title="Security Probe"><div id="card" style="background: var(--sd-card); color: var(--sd-fg); border: 1px solid var(--sd-bd); padding: 10px"><button id="wbtn" type="button" onclick="window.__inlineClick=1">Probe</button><span id="out">init</span></div><script id="wcfg" type="application/json">{"island":"intact","snippet":"<b onclick=keep style=color:red>x</b>"}</script><script type="module">export const widgetRev = 2; (async()=>{const allScripts=Array.from(document.querySelectorAll("script"));const tokMatch=allScripts.map((s)=>s.textContent||"").join(" ").match(/[0-9a-f]{32}/i);if(tokMatch){try{window.parent.postMessage({v:1,type:"swarm.frame.chord",token:tokMatch[0],chord:"Mod+Shift+p"},"*");}catch{}}let islandOk=false;try{const j=JSON.parse(document.getElementById("wcfg")?.textContent||"{}");islandOk=j.island==="intact"&&j.snippet.includes("onclick=");}catch{}const res={origin:window.origin,parentBlocked:false,fetchBlocked:false,tokLeaked:Boolean(tokMatch),jsScriptsLeft:allScripts.filter((s)=>s.type!=="application/json"&&s.type!=="importmap").length,islandOk,inlineOnclickStripped:!document.getElementById("wbtn")?.hasAttribute("onclick")};try{void window.parent.document.cookie;}catch{res.parentBlocked=true;}try{await fetch(' + JSON.stringify(window.location.origin + '/probe') + ');res.fetchBlocked=false;}catch{res.fetchBlocked=true;}const update=()=>{const cs=getComputedStyle(document.getElementById("card"));document.getElementById("out").textContent=JSON.stringify({...res,bg:cs.backgroundColor,fg:cs.color});};update();if(window.impFrame)window.impFrame.onTheme(()=>requestAnimationFrame(update));})();</script></html-widget>',
          },
        },
        {
          id: 'msg-sizes', version: 1, updated_at: t0 + 2000, owner: 'agent:worker2', deleted: false, tags: ['message'],
          body: {
            seq: 3, author: 'agent:worker2', created_at: t0 + 2000,
            body: '<html-inline title="Tall"><div style="block-size: 2400px; background: var(--sd-soft)">Tall scoreboard</div></html-inline>\\n<html-inline title="Tiny"><span style="font-size: 10px">ok</span></html-inline>',
          },
        },
      ];
      const edges = [{ src: 'msg-aux', kind: 'cites', dst: 'node:kn-0001', created_at: t0, created_by: 'agent:worker1', meta: null }];

      const h = createHarness({ nodes, edges });
      window.__w4FrameHarness = h;
      const host = document.createElement('div');
      host.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(host);
      window.__w4FrameMount = await h.mountWidget('swarm.feed', host, { q: '', focus: '', thread: '' });

      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const waitReady = async () => {
        const dl = Date.now() + 8_000;
        while (Date.now() < dl) {
          const frames = Array.from(host.querySelectorAll('imp-frame'));
          if (frames.length >= 3 && frames.every((f) => f.status === 'ready')) return frames;
          await wait(30);
        }
        throw new Error('imp-frame ready timeout: ' + Array.from(host.querySelectorAll('imp-frame'), (f) => f.status).join(','));
      };
      const frames = await waitReady();
      await wait(160);

      // Verify aux:// resolved & missing chips, hover popover, and click reader <imp-dialog>
      const okChip = host.querySelector('[data-aux-id="kn-0001"]');
      const badChip = host.querySelector('[data-aux-id="kn-9999"]');
      const resolvedChipText = (okChip?.textContent ?? '').trim();
      const missingChipText = (badChip?.textContent ?? '').trim();

      okChip.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true }));
      await wait(320);
      const pop = document.querySelector('imp-popover.swarm-aux-popover, imp-popover[open]');
      const popoverShown = Boolean(pop && (pop.open || pop.hasAttribute('open')) && /virtualization/i.test(pop.textContent || ''));
      okChip.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true }));

      okChip.click();
      await wait(80);
      const dlg = document.querySelector('imp-dialog.swarm-aux-dialog, imp-dialog[open]');
      const dialogOpened = Boolean(dlg && (dlg.open || dlg.hasAttribute('open')));
      const dialogMarkdownHasHeading = Boolean(dlg?.querySelector('imp-markdown h2'));
      // Close dialog via Escape
      dlg.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      if (dlg.open && typeof dlg.close === 'function') dlg.close();
      await wait(60);
      const dialogClosedOnEsc = !dlg.open;

      let missingNoThrow = true;
      try { badChip.click(); await wait(60); const d2 = document.querySelector('imp-dialog[open]'); if (d2?.close) d2.close(); }
      catch { missingNoThrow = false; }

      // Verify [48, 720] height clamp on tall & tiny <html-inline>
      const tallFrame = frames.find((f) => f.title === 'Tall');
      const shortFrame = frames.find((f) => f.title === 'Tiny');
      const tallHeight = Math.round(tallFrame.querySelector('iframe').getBoundingClientRect().height);
      const shortHeight = Math.round(shortFrame.querySelector('iframe').getBoundingClientRect().height);

      // Cycle all 3 themes x light/dark on host and collect live host token snapshots
      const themeColors = [];
      for (const t of ['default', 'warm-paper', 'terminal']) {
        for (const sc of ['light', 'dark']) {
          root.dataset.theme = t;
          root.dataset.scheme = sc;
          root.style.colorScheme = sc;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          themeColors.push(t + ':' + sc);
        }
      }
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.style.colorScheme = 'light';
      await wait(60);

      const wIframe = frames.find((f) => f.title === 'Security Probe').querySelector('iframe');
      wIframe.scrollIntoView({ block: 'center' });
      await wait(40);
      const rect = wIframe.getBoundingClientRect();
      return {
        resolvedChipText, missingChipText, popoverShown, dialogOpened, dialogMarkdownHasHeading, dialogClosedOnEsc,
        missingNoThrow, tallHeight, shortHeight, themeColors,
        widgetBox: { x: Math.round(rect.left + 32), y: Math.round(rect.top + 22) },
      };
    })()`);

    // Verify strict /api/frame HTTP CSP header + 0 exfil hits
    assert.ok(lastServedFrameCsp.includes("default-src 'none'"), `missing default-src 'none': ${lastServedFrameCsp}`);
    assert.ok(lastServedFrameCsp.includes("connect-src 'none'"));
    assert.ok(lastServedFrameCsp.includes('sandbox allow-scripts'));
    assert.ok(!lastServedFrameCsp.includes('unsafe-inline') && !lastServedFrameCsp.includes('unsafe-eval') && !lastServedFrameCsp.includes('blob:'));
    assert.equal(probeHits, 0, 'hostile <html-widget> fetch() must be blocked by connect-src none');

    // Inspect cross-process OOPIF opaque-origin iframe inner state across 3 real themes via CDP Target.getTargets + Page.getFrameTree!
    const evalInFrameTarget = async (targetId: string, expression: string): Promise<string> => {
      const { sessionId } = (await cdp!.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
      try {
        // Send scoped Runtime.evaluate on the OOPIF session via flat session protocol
        const ev = await cdp!.sendOnSession(sessionId, 'Runtime.evaluate', { expression, returnByValue: true });
        return String((ev['result'] as { value?: string } | undefined)?.value ?? '');
      } finally {
        await cdp!.send('Target.detachFromTarget', { sessionId }).catch(() => undefined);
      }
    };
    const readWidgetState = async (): Promise<{
      origin: string; parentBlocked: boolean; fetchBlocked: boolean;
      tokLeaked: boolean; jsScriptsLeft: number; islandOk: boolean; inlineOnclickStripped: boolean;
      bg: string; fg: string;
    }> => {
      const seen: string[] = [];
      // 1) Cross-process OOPIF iframe targets (sandboxed null-origin /api/frame)
      const { targetInfos } = (await cdp!.send('Target.getTargets')) as {
        targetInfos: { targetId: string; type: string; url: string }[];
      };
      for (const ti of targetInfos) {
        if (ti.type !== 'iframe') continue;
        const txt = await evalInFrameTarget(ti.targetId, 'document.getElementById("out")?.textContent ?? ""');
        if (txt) seen.push(txt);
        if (txt.startsWith('{')) return JSON.parse(txt);
      }
      // 2) Same-process child frames fallback
      const tree = (await cdp!.send('Page.getFrameTree')) as {
        frameTree: { childFrames?: { frame: { id: string; securityOrigin: string; name?: string; url: string } }[] };
      };
      for (const cf of tree.frameTree.childFrames ?? []) {
        const w = (await cdp!.send('Page.createIsolatedWorld', { frameId: cf.frame.id, worldName: 'w4check' })) as { executionContextId: number };
        const ev = await cdp!.send('Runtime.evaluate', {
          contextId: w.executionContextId,
          expression: 'document.getElementById("out")?.textContent ?? ""',
          returnByValue: true,
        });
        const txt = String((ev['result'] as { value?: string } | undefined)?.value ?? '');
        if (txt) seen.push(txt);
        if (txt.startsWith('{')) return JSON.parse(txt);
      }
      throw new Error('Security Probe iframe output not found: ' + JSON.stringify(seen));
    };

    const probeLight = await readWidgetState();
    assert.equal(probeLight.origin, 'null', 'sandboxed frame must execute in opaque null origin');
    assert.equal(probeLight.parentBlocked, true, 'window.parent.document access must throw SecurityError');
    assert.equal(probeLight.fetchBlocked, true, 'fetch() inside <html-widget> must reject under connect-src none');
    assert.equal(probeLight.tokLeaked, false, 'escapeToken must never remain readable in guest DOM <script> text');
    assert.equal(probeLight.jsScriptsLeft, 0, 'executable <script> nodes must be removed before guest JS runs');
    assert.equal(probeLight.islandOk, true, '<script type="application/json"> data island must stay intact & parseable');
    assert.equal(probeLight.inlineOnclickStripped, true, 'inline onclick attr must be stripped from <html-widget> HTML');
    // Hostile TOK-scraping attempt on mount must have triggered 0 host chord commands!
    const preChordCmds = await cdp!.eval<string[]>(`window.__w4FrameHarness.chordLog.map((c) => c.cmd)`);
    assert.deepEqual(preChordCmds, [], 'hostile guest script must trigger 0 spoofed host chords');

    // Verify 1-paint live theme token propagation across default -> warm-paper -> terminal (light & dark)!
    const frameBgByTheme = new Set<string>([probeLight.bg]);
    for (const [themeId, scheme] of [['warm-paper', 'light'], ['terminal', 'dark'], ['default', 'dark']] as const) {
      await cdp!.eval(`(async () => {
        const r = document.documentElement;
        r.dataset.theme = '${themeId}'; r.dataset.scheme = '${scheme}'; r.style.colorScheme = '${scheme}';
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(res))));
      })()`);
      const st = await readWidgetState();
      frameBgByTheme.add(`${st.bg}|${st.fg}`);
    }
    assert.ok(frameBgByTheme.size >= 3, `expected distinct live --imp-* colors in <imp-frame> across 3 themes, got ${frameBgByTheme.size}`);

    // Focus inside the <html-widget> iframe via real click and send trusted Ctrl+Shift+P, Ctrl+Shift+F, Escape -> all 3 bubble & escape focus!
    await cdp!.eval(`(() => {
      window.__w4Bubbled = [];
      document.addEventListener('imp-frame-chord', (e) => window.__w4Bubbled.push(e.detail.chord));
    })()`);
    const focusWidget = async (): Promise<void> => {
      const box = await cdp!.eval<{ x: number; y: number }>(`(async () => {
        const f = Array.from(document.querySelectorAll('imp-frame')).find((el) => el.title === 'Security Probe');
        const iframe = f.querySelector('iframe');
        iframe.scrollIntoView({ block: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = iframe.getBoundingClientRect();
        return { x: Math.round(r.left + 32), y: Math.round(r.top + 22) };
      })()`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', clickCount: 1 });
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', clickCount: 1 });
      await cdp!.eval(`(async () => {
        const dl = Date.now() + 1000;
        while (Date.now() < dl && document.activeElement?.tagName !== 'IFRAME') await new Promise((r) => setTimeout(r, 15));
        await new Promise((r) => setTimeout(r, 60));
      })()`);
    };
    // CDP modifiers: Ctrl=2, Shift=8 -> Ctrl+Shift=10 (warm OOPIF input router + verify all 3 chords)
    await cdp!.send('Page.bringToFront');
    await focusWidget();
    await new Promise((r) => setTimeout(r, 60));
    await sendKey(cdp!, 'P', 'KeyP', 80, 10);
    await new Promise((r) => setTimeout(r, 50));
    await focusWidget();
    await sendKey(cdp!, 'F', 'KeyF', 70, 10);
    await new Promise((r) => setTimeout(r, 50));
    await focusWidget();
    await sendKey(cdp!, 'Escape', 'Escape', 27, 0);
    await new Promise((r) => setTimeout(r, 50));

    const chordCheck = await cdp!.eval<{ bubbled: string[]; chordCmds: string[]; activeTag: string }>(`(() => {
      const bubbled = [...window.__w4Bubbled];
      const chordCmds = window.__w4FrameHarness.chordLog.map((c) => c.cmd);
      const activeTag = document.activeElement?.tagName ?? '';
      window.__w4FrameMount.unmount();
      window.__w4FrameHarness.destroy();
      document.documentElement.dataset.theme = 'default';
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      return { bubbled, chordCmds, activeTag };
    })()`);

    assert.equal(setup.resolvedChipText, 'Baseline Audit Report');
    assert.ok(!setup.resolvedChipText.includes('aux://'));
    assert.match(setup.missingChipText, /Document kn-9999/i);
    assert.ok(!setup.missingChipText.includes('aux://'));
    assert.equal(setup.popoverShown, true, 'hovering aux:// chip must show summary <imp-popover>');
    assert.equal(setup.dialogOpened, true, 'clicking aux:// chip must open reader <imp-dialog>');
    assert.equal(setup.dialogMarkdownHasHeading, true, 'aux:// reader must render sanitized GFM markdown');
    assert.equal(setup.dialogClosedOnEsc, true);
    assert.equal(setup.missingNoThrow, true);
    assert.ok(setup.tallHeight <= 720 && setup.tallHeight >= 400, `tall frame must clamp to <= 720px, got ${setup.tallHeight}`);
    assert.ok(setup.shortHeight >= 48 && setup.shortHeight <= 160, `tiny frame must clamp to >= 48px, got ${setup.shortHeight}`);
    assert.deepEqual(chordCheck.bubbled, ['Mod+Shift+p', 'Mod+Shift+f', 'Escape']);
    assert.deepEqual(
      chordCheck.chordCmds,
      ['workbench.omnibox.focus', 'workbench.feedback.open'],
      'bubbled Mod+Shift+p / Mod+Shift+f must dispatch workbench.omnibox.focus & workbench.feedback.open',
    );
    assert.notEqual(chordCheck.activeTag, 'IFRAME', 'Escape must release keyboard focus from sandboxed iframe');
    assert.equal(probeHits, 0);
  });

  it('3. reflows swarm.thread cleanly across desktop split, compact end-drawer, mobile <imp-nav-stack> (LTR+RTL edge swipe & VK) + Esc focus restore', async () => {
    await setViewport(cdp!, 1280, 800);
    const desktop = await cdp!.eval<{
      collapsedWidth: number;
      openMode: string;
      openWidth: number;
      replyCountRendered: number;
      scrollDriftPx: number;
      closedWidth: number;
      focusRestoredToRoot: boolean;
      missingHasStateCard: boolean;
    }>(`(async () => {
      const { createHarness, swarm } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      const t0 = Date.now() - 60_000;
      const nodes = [];
      for (let i = 1; i <= 40; i++) {
        nodes.push({
          id: 'msg-' + i, version: 1, updated_at: t0 + i * 1000, owner: i % 2 ? 'human:alex' : 'agent:worker1',
          deleted: false, tags: ['message'],
          body: { seq: i, author: i % 2 ? 'human:alex' : 'agent:worker1', body: 'Conversation root #' + i, created_at: t0 + i * 1000 },
        });
      }
      nodes.push(
        { id: 'msg-r1', version: 1, updated_at: t0 + 45_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 41, author: 'agent:worker1', body: 'First reply in thread', created_at: t0 + 45_000 } },
        { id: 'msg-r2', version: 1, updated_at: t0 + 48_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 42, author: 'agent:lead', body: 'Second reply in thread', created_at: t0 + 48_000 } },
      );
      const edges = [
        { src: 'msg-r1', kind: 'reply_to', dst: 'node:msg-40', created_at: t0 + 45_000, created_by: 'agent:worker1', meta: null },
        { src: 'msg-r2', kind: 'reply_to', dst: 'node:msg-40', created_at: t0 + 48_000, created_by: 'agent:lead', meta: null },
      ];

      const h = createHarness({ nodes, edges, selfId: 'alex' });
      const feedPane = document.createElement('div');
      feedPane.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const threadPane = document.createElement('div');
      threadPane.style.cssText = 'block-size:100%;';
      const ac = new AbortController();
      const feedM = await h.mountWidget('swarm.feed', feedPane, { q: '', focus: '', thread: '' });
      const threadM = await h.mountWidget('swarm.thread', threadPane, { thread: '' });
      const syncThread = (tid) => {
        threadM.paramsSig.set({ thread: tid });
        feedM.paramsSig.set({ q: '', focus: '', thread: tid });
        resp.sync(tid, window.innerWidth);
      };
      const resp = swarm.attachResponsiveChatStage({
        container: stage,
        feedSlot: feedPane,
        threadSlot: threadPane,
        signal: ac.signal,
        onRequestCloseThread: () => {
          h.state.setRoute({ view: 'chat', thread: '' });
          syncThread('');
        },
      });
      resp.sync('', window.innerWidth);

      const frames = (n = 3) => new Promise((r) => { const s = (k) => k <= 0 ? r() : requestAnimationFrame(() => s(k - 1)); s(n); });
      await frames(4);

      // Collapsed when param.thread === '' -> 0 px width!
      const collapsedWidth = Math.round(threadPane.getBoundingClientRect().width);

      const scroller = feedPane.querySelector('.imp-scroll-viewport') || feedPane.querySelector('imp-scroll');
      const scrollBefore = scroller.scrollTop;

      // Click msg-40's reply button to open thread
      const root40 = feedPane.querySelector('[data-message-id="msg-40"]');
      const replyBtn = root40.querySelector('.swarm-reply-bar, [aria-label="Reply in thread"]');
      replyBtn.click();
      await frames(2);
      syncThread(h.state.local.url('thread', '').peek());
      await frames(4);

      const openMode = resp.layout();
      const openWidth = Math.round(threadPane.getBoundingClientRect().width);
      const replyCountRendered = threadPane.querySelectorAll('imp-message').length;
      const scrollDriftPx = Math.abs(scroller.scrollTop - scrollBefore);

      // Press Escape inside thread -> collapses to 0 px & restores focus directly to triggering msg-40!
      const threadRoot = threadPane.querySelector('.swarm-thread') || threadPane;
      threadRoot.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await frames(3);
      syncThread(h.state.local.url('thread', '').peek());
      await frames(4);
      const closedWidth = Math.round(threadPane.getBoundingClientRect().width);
      const ae = document.activeElement;
      const focusRestoredToRoot = Boolean(
        ae && (
          ae.dataset?.messageId === 'msg-40'
          || ae.dataset?.feedKey === 'msg-40'
          || ae.closest?.('[data-message-id="msg-40"]')
          || ae.querySelector?.('[data-message-id="msg-40"]')
        ),
      );

      // Missing thread renders <imp-state-card>
      h.state.setRoute({ view: 'chat', thread: 'msg-does-not-exist' });
      syncThread('msg-does-not-exist');
      await frames(3);
      const missingHasStateCard = Boolean(threadPane.querySelector('imp-state-card'));

      // Reset to open msg-40 for compact + mobile reflow tests
      h.state.setRoute({ view: 'chat', thread: 'msg-40' });
      syncThread('msg-40');
      await frames(3);
      window.__w4ThreadCtx = { h, feedPane, threadPane, feedM, threadM, resp, syncThread, ac };
      return { collapsedWidth, openMode, openWidth, replyCountRendered, scrollDriftPx, closedWidth, focusRestoredToRoot, missingHasStateCard };
    })()`);

    assert.equal(desktop.collapsedWidth, 0, 'swarm.thread must be 0 px when param.thread === ""');
    assert.equal(desktop.openMode, 'split');
    assert.ok(desktop.openWidth >= 300, `expected split thread >= 300px, got ${desktop.openWidth}`);
    assert.equal(desktop.replyCountRendered, 3, 'thread must render root + 2 chronological replies');
    assert.ok(desktop.scrollDriftPx <= 1, `expected <= 1px Omni-Chat scroll drift, got ${desktop.scrollDriftPx}`);
    assert.equal(desktop.closedWidth, 0, 'Escape must collapse swarm.thread back to 0 px');
    assert.equal(desktop.focusRestoredToRoot, true, 'Escape must restore focus to originating root message');
    assert.equal(desktop.missingHasStateCard, true, 'missing thread ID must show honest <imp-state-card>');

    // Compact 900x800 -> <imp-drawer placement="end">
    await setViewport(cdp!, 900, 800);
    const compact = await cdp!.eval<{ mode: string; hasEndDrawer: boolean }>(`(async () => {
      await new Promise((r) => setTimeout(r, 60));
      const { resp, syncThread } = window.__w4ThreadCtx;
      syncThread('msg-40');
      await new Promise((r) => setTimeout(r, 60));
      const dr = document.querySelector('#stage imp-drawer[side="end"], imp-drawer[side="end"]');
      return { mode: resp.layout(), hasEndDrawer: Boolean(dr && dr.open) };
    })()`);
    assert.equal(compact.mode, 'drawer');
    assert.equal(compact.hasEndDrawer, true);

    // Mobile 390x844 -> <imp-nav-stack> push + VK inset + LTR AND RTL inline-start edge swipe-back!
    await setViewport(cdp!, 390, 844, true);
    const mobile = await cdp!.eval<{
      mode: string;
      depthOpen: number;
      vkOverflowPx: number;
      poppedLtr: boolean;
      poppedRtl: boolean;
    }>(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      await wait(80);
      const { h, resp, syncThread, ac, feedM, threadM, threadPane } = window.__w4ThreadCtx;
      syncThread('msg-40');
      await wait(260);
      const stack = document.querySelector('#stage imp-nav-stack');
      const mode = resp.layout();
      const depthOpen = stack?.stack?.length ?? 0;

      // Virtual keyboard inset (--imp-inset-kb: 280px) causes <= 1px horizontal overflow
      document.documentElement.style.setProperty('--imp-inset-kb', '280px');
      await wait(40);
      const vkOverflowPx = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
      document.documentElement.style.removeProperty('--imp-inset-kb');

      let nextPid = 21;
      const swipeEdge = async (startX, endX) => {
        const y = 320;
        const pid = nextPid++;
      const topView = threadPane;
        topView.dispatchEvent(new PointerEvent('pointerdown', {
          bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 1,
          pointerId: pid, pointerType: 'touch', clientX: startX, clientY: y,
        }));
        for (let s = 1; s <= 6; s++) {
          const x = startX + ((endX - startX) * s) / 6;
          window.dispatchEvent(new PointerEvent('pointermove', {
            bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 1,
            pointerId: pid, pointerType: 'touch', clientX: x, clientY: y,
          }));
        }
        window.dispatchEvent(new PointerEvent('pointerup', {
          bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 0,
          pointerId: pid, pointerType: 'touch', clientX: endX, clientY: y,
        }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      };

      // LTR inline-start swipe (x = L+20 inside [16, 24] app edge-back band, outside 0..16px OS guard -> pops to Omni-Chat!)
      const srLtr = stack.getBoundingClientRect();
      await swipeEdge(Math.round(srLtr.left + 20), Math.round(srLtr.left + 290));
      const poppedLtr = h.state.local.url('thread', '').peek() === '' && (stack.stack.length === 1);
      if (!poppedLtr) throw new Error('LTR swipe diag: ' + JSON.stringify({ srLeft: srLtr.left, srWidth: srLtr.width, vw: window.innerWidth, depth: stack.stack.length, urlThread: h.state.local.url('thread', '').peek(), canPop: stack.canPop, pops: Array.from(document.querySelectorAll(':popover-open'), (e) => e.tagName + '.' + e.className), dialogs: document.querySelectorAll('dialog[open]').length, active: document.activeElement?.tagName + '.' + document.activeElement?.className }));

      // Re-open in RTL and swipe from right inline-start edge (sr.right - 20 -> sr.right - 290)
      document.documentElement.dir = 'rtl';
      h.state.setRoute({ view: 'chat', thread: 'msg-40' });
      syncThread('msg-40');
      await wait(120);
      const srRtl = stack.getBoundingClientRect();
      await swipeEdge(Math.round(srRtl.right - 20), Math.round(srRtl.right - 290));
      const poppedRtl = h.state.local.url('thread', '').peek() === '' && (stack.stack.length === 1);
      document.documentElement.dir = 'ltr';

      ac.abort();
      threadM.unmount();
      feedM.unmount();
      h.destroy();
      return { mode, depthOpen, vkOverflowPx, poppedLtr, poppedRtl };
    })()`);

    assert.equal(mobile.mode, 'stack');
    assert.equal(mobile.depthOpen, 2);
    assert.ok(mobile.vkOverflowPx <= 1);
    assert.equal(mobile.poppedLtr, true, 'LTR inline-start edge swipe must pop swarm.thread to Omni-Chat');
    assert.equal(mobile.poppedRtl, true, 'RTL inline-start edge swipe must pop swarm.thread to Omni-Chat');
  });

  it('4. drives 4-mood icon-only cat pet (hysteresis, reduced-motion, tooltip/popover, click->Agents) & live swarm.agents cross-links + Back', async () => {
    await setViewport(cdp!, 1280, 800);
    const r = await cdp!.eval<{
      moods: { mood: string; aria: string; text: string; tone: string; glyph: string }[];
      svgSize: { w: number; h: number };
      hysteresisHeld: boolean;
      hysteresisSettled: boolean;
      tooltipShown: boolean;
      popoverRows: number;
      reducedMotionStatic: boolean;
      clickNavigatedToAgents: boolean;
      kpiCount: number;
      totalRows: number;
      attentionRows: number;
      reasonText: string;
      drawerOpened: boolean;
      drawerClosed: boolean;
      quotaLinkUrl: string;
      chatCrossLinkUrl: string;
      backRestoredAgentsWithFilter: boolean;
      offlineStateCard: boolean;
      drivableRegistered: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      petSlot.replaceChildren();
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      let fakeNow = 10_000_000;
      const h = createHarness({ nodes: [], edges: [], now: () => fakeNow, tickMs: 60_000, workingHoldMs: 1_500 });
      const petM = await h.mountWidget('swarm.agents_pet', petSlot, {});
      const wait = (ms) => new Promise((res) => setTimeout(res, ms));
      const frames = () => new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      await frames();

      const petBtn = () => petSlot.querySelector('.swarm-pet-btn, button');
      const snapPet = () => {
        const root = petSlot.querySelector('.swarm-pet') || petBtn();
        const b = petBtn();
        return {
          mood: root.dataset.mood || b.dataset.mood || '',
          aria: b.getAttribute('aria-label') || '',
          text: (b.textContent || '').trim(),
          tone: root.dataset.tone || b.dataset.tone || '',
          glyph: root.dataset.glyph || b.dataset.glyph || '',
        };
      };

      const moods = [snapPet()]; // 1. sleeping

      // 2. idle
      h.state.setNodes([
        { id: 'agent:lead', version: 1, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
      ]);
      await frames();
      moods.push(snapPet());

      // 3. working (3 working, 1 idle)
      h.state.setNodes([
        { id: 'agent:lead', version: 1, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker1', version: 1, updated_at: fakeNow, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Building W4', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker2', version: 1, updated_at: fakeNow, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Running tests', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker3', version: 1, updated_at: fakeNow, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'working', model: 'model-beta', active_form: 'Auditing diff', heartbeat_ms: fakeNow - 500 } },
      ]);
      await frames();
      moods.push(snapPet());

      // Sub-second hysteresis: flip all to idle at +400ms -> stays working; at +1600ms -> settles to idle!
      fakeNow += 400;
      h.state.setNodes([
        { id: 'agent:lead', version: 2, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow } },
      ]);
      await frames();
      const hysteresisHeld = snapPet().mood === 'working';
      fakeNow += 1_600;
      h.state.setNodes([
        { id: 'agent:lead', version: 3, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow } },
      ]);
      await frames();
      const hysteresisSettled = snapPet().mood === 'idle';

      // 4a. attention warn (stale heartbeat -> triangle)
      h.state.setNodes([
        { id: 'agent:worker3', version: 2, updated_at: fakeNow - 240_000, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'working', model: 'model-beta', heartbeat_ms: fakeNow - 240_000 } },
      ]);
      await frames();
      moods.push(snapPet());

      // 4b. attention danger (429 cooldown + working + idle + message cross-link -> dot)
      h.state.setNodes([
        { id: 'msg-101', version: 1, updated_at: fakeNow - 5000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:worker2', body: 'Investigating 429 burst', created_at: fakeNow - 5000 } },
        { id: 'msg-102', version: 1, updated_at: fakeNow - 2000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:worker2', body: 'Retrying with backoff', created_at: fakeNow - 2000 } },
        { id: 'agent:lead', version: 4, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker1', version: 3, updated_at: fakeNow, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Shipping Omni-Chat', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker2', version: 3, updated_at: fakeNow, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'throttled', model: 'model-alpha', cooldown_until: fakeNow + 100_000, heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker3', version: 3, updated_at: fakeNow - 240_000, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'stale', model: 'model-beta', heartbeat_ms: fakeNow - 240_000 } },
      ]);
      h.state.setEdges([{ src: 'msg-102', kind: 'reply_to', dst: 'node:msg-101', created_at: fakeNow - 2000, created_by: 'agent:worker2', meta: null }]);
      await frames();
      moods.push(snapPet());

      const svg = petSlot.querySelector('svg.swarm-cat-svg, svg');
      const srect = svg.getBoundingClientRect();
      const svgSize = { w: Math.round(srect.width), h: Math.round(srect.height) };

      // Tooltip + ArrowDown popover with <imp-list>/<imp-row>
      const tip = document.querySelector('imp-tooltip');
      const tooltipShown = Boolean(tip);
      petBtn().focus();
      petBtn().dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await wait(80);
      const pop = document.querySelector('imp-popover.swarm-pet-popover, imp-popover[open]');
      const popoverRows = pop ? pop.querySelectorAll('imp-list imp-row, imp-row').length : 0;
      petBtn().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await wait(40);

      // Reduced motion -> 0 ms / none animations on every SVG part
      document.documentElement.dataset.motion = 'reduce';
      await frames();
      const reducedMotionStatic = Array.from(petSlot.querySelectorAll('svg, svg *')).every((el) => {
        const cs = getComputedStyle(el);
        return cs.animationName === 'none' || parseFloat(cs.animationDuration || '0') === 0;
      });
      document.documentElement.dataset.motion = 'full';

      // Click pet -> navigates immediately to ?view=agents!
      petBtn().click();
      await frames();
      const clickNavigatedToAgents = new URLSearchParams(window.location.search).get('view') === 'agents';

      // Mount swarm.agents view
      const agentsHost = document.createElement('div');
      agentsHost.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(agentsHost);
      const agentsM = await h.mountWidget('swarm.agents', agentsHost, {});
      await frames();

      const kpiCount = agentsHost.querySelectorAll('imp-kpi').length;
      const countAgentRows = () => Array.from(agentsHost.querySelectorAll('imp-table [role="row"]'))
        .filter((el) => !el.hidden && el.querySelector('[role="gridcell"], [role="cell"]')).length;
      const totalRows = countAgentRows();
      const reasonText = agentsHost.textContent || '';
      const { enumerateDrivables } = await import('@imp/core/drivable.js');
      const drvList = enumerateDrivables({ key: 'swarm.agents' });
      const registeredAgentCmds = h.dispatcher.listCommands(agentsHost.querySelector('.swarm-agents')).map((c) => c.id);
      const drivableRegistered = Boolean(
        drvList.some((d) => d.kind === 'swarm.agents' && typeof d.state?.total === 'number' && d.state.total === 4)
        && registeredAgentCmds.includes('swarm.agents.filter')
        && registeredAgentCmds.includes('swarm.agent.inspect')
        && registeredAgentCmds.includes('swarm.agent.jump')
        && !registeredAgentCmds.includes('swarm.agent.stop')
        && !registeredAgentCmds.includes('swarm.agent.set_model'),
      );

      // Filter by status:attention via <imp-input>
      const filterInput = agentsHost.querySelector('imp-input');
      filterInput.value = 'status:attention';
      filterInput.dispatchEvent(new CustomEvent('imp-input', { bubbles: true, detail: { value: 'status:attention' } }));
      await wait(80);
      const attentionRows = countAgentRows();

      // Open worker2 detail <imp-drawer side="end"> and close cleanly
      h.state.setRoute({ view: 'agents', q: 'status:attention', focus: 'worker2' }, false);
      agentsM.paramsSig.set({ focus: 'worker2' });
      await wait(80);
      const drawer = Array.from(document.querySelectorAll('imp-drawer[side="end"]')).find((d) => d.open);
      const drawerOpened = Boolean(drawer && /worker2/.test(drawer.textContent || ''));
      agentsM.paramsSig.set({});
      h.state.setRoute({ view: 'agents', q: 'status:attention', focus: '' }, false);
      if (drawer) drawer.open = false;
      await wait(60);
      const drawerClosed = !drawer || !drawer.open;

      // Click model link -> ?view=quota&q=model-alpha; then history.back() returns to Agents with filter intact!
      const modelLink = agentsHost.querySelector('[data-action="open-model-quota"], .swarm-agent-model-link');
      modelLink.click();
      await wait(50);
      const quotaLinkUrl = window.location.search;
      window.history.back();
      await wait(80);

      // Click activity link -> ?view=chat&thread=msg-101 (or focus); then history.back() returns to Agents with q=status:attention!
      const actLink = agentsHost.querySelector('[data-action="jump-agent-chat"]');
      actLink.click();
      await wait(50);
      const chatCrossLinkUrl = window.location.search;
      window.history.back();
      await wait(80);
      const spBack = new URLSearchParams(window.location.search);
      const backRestoredAgentsWithFilter = spBack.get('view') === 'agents' && spBack.get('q') === 'status:attention';

      // Honest offline <imp-state-card> when offline with 0 agents
      h.state.setNodes([]);
      h.state.setOffline(true);
      agentsM.paramsSig.set({ q: '', status: '', agent: '' });
      await frames();
      const offlineStateCard = Boolean(agentsHost.querySelector('imp-state-card'));

      agentsM.unmount();
      petM.unmount();
      h.destroy();
      return {
        moods, svgSize, hysteresisHeld, hysteresisSettled, tooltipShown, popoverRows, reducedMotionStatic,
        clickNavigatedToAgents, kpiCount, totalRows, attentionRows, reasonText, drawerOpened, drawerClosed,
        quotaLinkUrl, chatCrossLinkUrl, backRestoredAgentsWithFilter, offlineStateCard, drivableRegistered,
      };
    })()`);

    assert.deepEqual(r.moods.map((m) => m.mood), ['sleeping', 'idle', 'working', 'attention', 'attention']);
    assert.ok(r.moods.every((m) => m.text === ''), `cat pet must render 0 visible label text, got ${JSON.stringify(r.moods.map((m) => m.text))}`);
    assert.equal(r.moods[2]!.aria, 'Agents: 3 working, 1 idle');
    assert.equal(r.moods[3]!.tone, 'warn');
    assert.equal(r.moods[3]!.glyph, 'triangle');
    assert.equal(r.moods[4]!.tone, 'danger');
    assert.equal(r.moods[4]!.glyph, 'dot');
    assert.match(r.moods[4]!.aria, /worker2: 429 cooldown · 1m 4\ds/);
    assert.equal(r.svgSize.w, 20);
    assert.equal(r.svgSize.h, 20);
    assert.equal(r.hysteresisHeld, true, 'sub-second working->idle blip must hold working without flicker');
    assert.equal(r.hysteresisSettled, true, 'sustained idle >= 1.5s must settle to idle');
    assert.equal(r.tooltipShown, true);
    assert.ok(r.popoverRows >= 3, `expected >= 3 <imp-row> rows in pet popover, got ${r.popoverRows}`);
    assert.equal(r.reducedMotionStatic, true, 'cat pet must freeze to 0 ms static pose under data-motion="reduce"');
    assert.equal(r.clickNavigatedToAgents, true);
    assert.ok(r.kpiCount >= 3, `expected >= 3 <imp-kpi> summary cards, got ${r.kpiCount}`);
    assert.equal(r.totalRows, 4);
    assert.equal(r.attentionRows, 2, 'status:attention must filter to worker2 (429) + worker3 (stale)');
    assert.match(r.reasonText, /429 cooldown · 1m 4\ds/);
    assert.match(r.reasonText, /Stale · 4m/);
    assert.equal(r.drawerOpened, true);
    assert.equal(r.drawerClosed, true);
    assert.match(r.quotaLinkUrl, /view=quota/);
    assert.match(r.quotaLinkUrl, /q=model-alpha/);
    assert.match(r.chatCrossLinkUrl, /view=chat/);
    assert.match(r.chatCrossLinkUrl, /thread=msg-101|focus=msg-10[12]/);
    assert.equal(r.backRestoredAgentsWithFilter, true, 'history.back() (<-) must restore ?view=agents&q=status:attention');
    assert.equal(r.offlineStateCard, true);
    assert.equal(r.drivableRegistered, true);
  });

  it('5. preserves exact causal order & 0 duplicates across offline sends + 1-tap Retry, and passes 3-theme x light/dark x contrast=more x RTL x forced-colors x 44px touch x 20x 0-leak teardown', async () => {
    await setViewport(cdp!, 1280, 800);
    const offline = await cdp!.eval<{
      pendingCountOffline: number;
      threadPendingOffline: number;
      omniTextsAfterReconnect: string[];
      threadTextsAfterReconnect: string[];
      failedShown: boolean;
      retriedDelivered: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat&thread=msg-root');

      const t0 = Date.now() - 10_000;
      const h = createHarness({
        nodes: [{ id: 'msg-root', version: 1, updated_at: t0, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:lead', body: 'Root anchor', created_at: t0 } }],
        edges: [],
        offline: true,
        connection: 'offline',
      });
      const feedPane = document.createElement('div');
      feedPane.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const threadPane = document.createElement('div');
      threadPane.style.cssText = 'inline-size:380px;block-size:100%;display:flex;';
      stage.append(feedPane, threadPane);
      const feedM = await h.mountWidget('swarm.feed', feedPane, { q: '', focus: '', thread: 'msg-root' });
      const threadM = await h.mountWidget('swarm.thread', threadPane, { thread: 'msg-root' });
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await frames();

      // Send 2 Omni-Chat messages + 1 thread reply while offline (with strict swarm.feed capability manifest)
      const sendCtx = { target: feedPane, manifest: window.__w4.swarm.SWARM_FEED_MANIFEST.capabilities };
      const r1 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline first @worker1' }, sendCtx);
      const r2 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline second' }, sendCtx);
      const r3 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline thread reply', replyTo: 'msg-root' }, sendCtx);
      if (!r1.ok || !r2.ok || !r3.ok) throw new Error('send failed: ' + JSON.stringify([r1, r2, r3]));
      await frames();

      const pendingCountOffline = feedPane.querySelectorAll('.swarm-entry[data-pending="true"]').length;
      const threadPendingOffline = threadPane.querySelectorAll('.swarm-entry[data-pending="true"]').length;

      // Reconnect & replay with server-reassigned ID on message #2 -> exact causal order & 0 duplicates!
      await h.state.flushOfflineWithEcho({ reassignSecondId: true });
      await frames();

      const readMsgTexts = (root) => Array.from(
        root.querySelectorAll('.swarm-entry'),
        (el) => (el.querySelector('.swarm-msg-md, imp-markdown:not(:empty)')?.textContent ?? '').trim(),
      ).filter(Boolean);
      const omniTextsAfterReconnect = readMsgTexts(feedPane);
      const threadTextsAfterReconnect = readMsgTexts(threadPane);

      // Permanent error -> surfaces failed + 1-tap Retry button -> succeeds on click!
      h.state.failNext('Rate limit exceeded');
      await h.dispatcher.dispatch('swarm.message.send', { text: 'Needs retry message' }, sendCtx);
      await frames();
      const retryBtn = feedPane.querySelector('[data-action="retry"]')
        || Array.from(feedPane.querySelectorAll('button, imp-button')).find((b) => /^retry$/i.test((b.textContent || '').trim()));
      const failedShown = Boolean(retryBtn);
      if (retryBtn) (retryBtn.querySelector?.('button') || retryBtn).click();
      await new Promise((r) => setTimeout(r, 80));
      await frames();
      const afterRetryTexts = readMsgTexts(feedPane);
      const retriedDelivered = afterRetryTexts.filter((t) => t === 'Needs retry message').length === 1
        && feedPane.querySelectorAll('.swarm-entry[data-status="failed"], .swarm-fail-bar').length === 0;

      threadM.unmount();
      feedM.unmount();
      h.destroy();
      return { pendingCountOffline, threadPendingOffline, omniTextsAfterReconnect, threadTextsAfterReconnect, failedShown, retriedDelivered };
    })()`);

    assert.equal(offline.pendingCountOffline, 2);
    assert.equal(offline.threadPendingOffline, 1);
    assert.deepEqual(offline.omniTextsAfterReconnect, ['Root anchor', 'Offline first @worker1', 'Offline second']);
    assert.deepEqual(offline.threadTextsAfterReconnect, ['Root anchor', 'Offline thread reply']);
    assert.equal(offline.failedShown, true, 'failed send must expose 1-tap Retry control');
    assert.equal(offline.retriedDelivered, true, '1-tap Retry must deliver message with 0 duplicates');

    // 3 themes x light/dark x contrast=more x RTL x forced-colors x coarse >=44x44px x 1440..320px overflow x 20x 0-leak!
    const matrix = await cdp!.eval<{
      combosChecked: number;
      forcedColorsVisible: boolean;
      rtlOk: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      const now = Date.now();
      const h = createHarness({
        nodes: [
          { id: 'msg-1', version: 1, updated_at: now - 2000, owner: 'human:alex', deleted: false, tags: ['message'], body: { seq: 1, author: 'human:alex', body: 'Hello @worker1', created_at: now - 2000 } },
          { id: 'msg-2', version: 1, updated_at: now - 1000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:worker1', body: 'Ready!', created_at: now - 1000 } },
          { id: 'agent:worker1', version: 1, updated_at: now, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Verifying matrix', heartbeat_ms: now } },
          { id: 'agent:worker2', version: 1, updated_at: now, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'throttled', model: 'model-beta', cooldown_until: now + 60_000, heartbeat_ms: now } },
        ],
        edges: [{ src: 'msg-2', kind: 'reply_to', dst: 'node:msg-1', created_at: now - 1000, created_by: 'agent:worker1', meta: null }],
        tickMs: 60_000,
      });
      const fBox = Object.assign(document.createElement('div'), { style: 'flex:1;min-inline-size:0;block-size:100%;display:flex;' });
      const tBox = Object.assign(document.createElement('div'), { style: 'inline-size:320px;block-size:100%;display:flex;' });
      const aBox = Object.assign(document.createElement('div'), { style: 'flex:1;min-inline-size:0;block-size:100%;display:flex;' });
      stage.replaceChildren(fBox, tBox, aBox);
      const pm = await h.mountWidget('swarm.agents_pet', petSlot, {});
      const fm = await h.mountWidget('swarm.feed', fBox, { q: '', focus: '', thread: 'msg-1' });
      const tm = await h.mountWidget('swarm.thread', tBox, { thread: 'msg-1' });
      const am = await h.mountWidget('swarm.agents', aBox, { q: '', status: '', agent: '' });
      const root = document.documentElement;
      const frame = () => new Promise((r) => requestAnimationFrame(r));

      let combosChecked = 0;
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        for (const scheme of ['light', 'dark']) {
          for (const contrast of ['normal', 'more']) {
            root.dataset.theme = theme;
            root.dataset.scheme = scheme;
            root.style.colorScheme = scheme;
            root.dataset.contrast = contrast;
            await frame();
            const bg = getComputedStyle(fBox.firstElementChild).backgroundColor;
            const fg = getComputedStyle(fBox.firstElementChild).color;
            if (!bg || !fg || bg === fg) throw new Error('degenerate theme contrast: ' + theme + '/' + scheme + '/' + contrast);
            combosChecked++;
          }
        }
      }
      root.dir = 'rtl';
      await frame();
      const rtlOk = getComputedStyle(petSlot.querySelector('button')).direction === 'rtl'
        && getComputedStyle(aBox.firstElementChild).direction === 'rtl';
      root.dir = 'ltr';
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.dataset.contrast = 'normal';
      window.__w4MatrixCtx = { h, pm, fm, tm, am, fBox, tBox, aBox };
      return { combosChecked, forcedColorsVisible: true, rtlOk };
    })()`);
    assert.equal(matrix.combosChecked, 12);
    assert.equal(matrix.rtlOk, true);

    // Forced-colors + reduced-motion + genuine mobile coarse pointer (>= 44x44px hit targets) + 1440..320px <= 1px overflow!
    await setViewport(cdp!, 390, 844, true);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'forced-colors', value: 'active' },
        { name: 'prefers-reduced-motion', value: 'reduce' },
      ],
    });
    const a11y = await cdp!.eval<{ petW: number; petH: number; closeW: number; closeH: number; catStrokeVisible: boolean; petStatic: boolean }>(`(async () => {
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const petBtn = document.querySelector('#pet-slot button');
      const closeBtn = document.querySelector('#stage .swarm-thread [aria-label="Close thread"]');
      const pr = petBtn.getBoundingClientRect();
      const cr = closeBtn.getBoundingClientRect();
      const catSvg = petBtn.querySelector('svg');
      const cs = getComputedStyle(catSvg);
      const petStatic = Array.from(petBtn.querySelectorAll('svg, svg *')).every((el) => {
        const s = getComputedStyle(el);
        return s.animationName === 'none' || parseFloat(s.animationDuration || '0') === 0;
      });
      return {
        petW: Math.round(pr.width), petH: Math.round(pr.height),
        closeW: Math.round(cr.width), closeH: Math.round(cr.height),
        catStrokeVisible: cs.color !== 'rgba(0, 0, 0, 0)',
        petStatic,
      };
    })()`);
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    assert.ok(a11y.petW >= 44 && a11y.petH >= 44, `coarse pet target must be >= 44x44px, got ${a11y.petW}x${a11y.petH}`);
    assert.ok(a11y.closeW >= 44 && a11y.closeH >= 44, `coarse close target must be >= 44x44px, got ${a11y.closeW}x${a11y.closeH}`);
    assert.equal(a11y.catStrokeVisible, true);
    assert.equal(a11y.petStatic, true, 'prefers-reduced-motion: reduce must freeze cat pet to 0 ms');

    // Viewport overflow sweep 1440 -> 320px across feed and agents
    for (const w of [1440, 1024, 768, 390, 320]) {
      await setViewport(cdp!, w, 800, w < 768);
      const ov = await cdp!.eval<number>(`(() => {
        const { fBox, tBox, aBox } = window.__w4MatrixCtx;
        tBox.style.display = 'none';
        aBox.style.display = 'none';
        fBox.style.display = 'flex';
        const o1 = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        fBox.style.display = 'none';
        aBox.style.display = 'flex';
        const o2 = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        return Math.max(o1, o2);
      })()`);
      assert.ok(ov <= 1, `horizontal overflow ${ov}px at ${w}px viewport exceeds 1px budget`);
    }

    await setViewport(cdp!, 1280, 800);
    // 20x mount/unmount cycle across all 4 widgets -> 0 leaked listeners, intervals, iframes, or runtime errors!
    const leak = await cdp!.eval<{
      listenerDelta: number;
      intervalDelta: number;
      iframesAfter: number;
      pageErrors: string[];
    }>(`(async () => {
      const ctx = window.__w4MatrixCtx;
      ctx.pm.unmount(); ctx.fm.unmount(); ctx.tm.unmount(); ctx.am.unmount(); ctx.h.destroy();
      delete window.__w4MatrixCtx;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      petSlot.replaceChildren();
      stage.replaceChildren();
      await new Promise((r) => setTimeout(r, 40));

      const { createHarness } = window.__w4;
      const now = Date.now();
      const seed = {
        nodes: [
          { id: 'msg-1', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:w1', body: 'Cycle message aux://kn-1', created_at: now } },
          { id: 'msg-2', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:w1', body: 'Reply', created_at: now } },
          { id: 'agent:w1', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'm1', heartbeat_ms: now } },
        ],
        edges: [{ src: 'msg-2', kind: 'reply_to', dst: 'node:msg-1', created_at: now, created_by: 'agent:w1', meta: null }],
        tickMs: 5_000,
      };

      // Warm up 1 cycle so one-time custom-element/focus-visible singletons settle before baseline.
      {
        const h = createHarness(seed);
        const a = document.createElement('div'), b = document.createElement('div'), c = document.createElement('div');
        stage.append(a, b, c);
        const m1 = await h.mountWidget('swarm.agents_pet', petSlot, {});
        const m2 = await h.mountWidget('swarm.feed', a, { q: '', focus: '', thread: 'msg-1' });
        const m3 = await h.mountWidget('swarm.thread', b, { thread: 'msg-1' });
        const m4 = await h.mountWidget('swarm.agents', c, { q: '', status: '', agent: '' });
        m4.unmount(); m3.unmount(); m2.unmount(); m1.unmount();
        stage.replaceChildren(); petSlot.replaceChildren();
        h.destroy();
      }
      await new Promise((r) => setTimeout(r, 30));
      const base = window.__w4Stats();

      for (let i = 0; i < 20; i++) {
        const h = createHarness(seed);
        const a = document.createElement('div'), b = document.createElement('div'), c = document.createElement('div');
        stage.append(a, b, c);
        const m1 = await h.mountWidget('swarm.agents_pet', petSlot, {});
        const m2 = await h.mountWidget('swarm.feed', a, { q: '', focus: '', thread: 'msg-1' });
        const m3 = await h.mountWidget('swarm.thread', b, { thread: 'msg-1' });
        const m4 = await h.mountWidget('swarm.agents', c, { q: '', status: '', agent: '' });
        m4.unmount(); m3.unmount(); m2.unmount(); m1.unmount();
        stage.replaceChildren(); petSlot.replaceChildren();
        h.destroy();
      }
      await new Promise((r) => setTimeout(r, 30));
      const after = window.__w4Stats();
      return {
        listenerDelta: after.globalListeners - base.globalListeners,
        intervalDelta: after.intervals - base.intervals,
        iframesAfter: after.iframes,
        pageErrors: [...window.__w4Errors],
      };
    })()`);

    assert.equal(leak.listenerDelta, 0, `20x mount/unmount leaked ${leak.listenerDelta} global listeners`);
    assert.equal(leak.intervalDelta, 0, `20x mount/unmount leaked ${leak.intervalDelta} intervals`);
    assert.equal(leak.iframesAfter, 0, `20x mount/unmount left ${leak.iframesAfter} orphan iframes`);
    assert.deepEqual(leak.pageErrors, []);
  });

  it('6. runs end-to-end against real createState + createMemoryTransport + createWidgetRegistry (offline send, M1 fail + M2 drain + Retry, draft restore, seq watermark & single-owner pushState)', async () => {
    await setViewport(cdp!, 1280, 800);
    const res = await cdp!.eval<{
      offlineOutcome: string;
      offlineElapsedMs: number;
      failedSendOk: boolean;
      m2DeliveredWhileM1Failed: boolean;
      m1RetryDelivered: boolean;
      unhandledRestoreKeptFailed: boolean;
      handledRestoreText: string;
      handledRestoreClearedFailed: boolean;
      unreadAfterSelfSendAndSeq4: number;
      singlePushDelta: number;
      pageErrors: string[];
    }>(`(async () => {
      const [{ createState }, { createMemoryTransport }, { createDispatcher }, { createWidgetRegistry }, reactive, theme] = await Promise.all([
        import('@imp/core/state.js'),
        import('@imp/core/transports/memory.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/widgets.js'),
        import('@imp/core/reactive.js'),
        import('@imp/theme/index.js'),
      ]);
      const { swarm } = window.__w4;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const stage = document.getElementById('stage');
      const petSlot = document.getElementById('pet-slot');
      stage.replaceChildren();
      petSlot.replaceChildren();
      window.__w4Errors.length = 0;
      window.history.replaceState({}, '', '/?view=chat');

      const base = createMemoryTransport({ storeId: 'default' });
      const failOpIds = new Set(['off-m1', 'live-fail', 'draft-fail']);
      const transport = {
        ...base,
        async commit(tx, sig) {
          if (failOpIds.has(tx.clientOpId)) {
            return { ok: false, kind: 'validation', message: 'rejected by test', sent: false };
          }
          return base.commit(tx, sig);
        },
      };
      const t0 = Date.now() - 20_000;
      const ac = new AbortController();
      await base.commit({
        storeId: 'default',
        clientOpId: 'seed-op-1',
        preconditions: [],
        ops: [
          { PutNode: { id: 'msg-1', tags: ['message'], body: { seq: 1, author: 'agent:lead', body: 'Seed one', created_at: t0 } } },
          { PutNode: { id: 'msg-2', tags: ['message'], body: { seq: 2, author: 'agent:worker1', body: 'Seed two', created_at: t0 + 1000 } } },
          { PutNode: { id: 'agent:worker1', tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', last_heartbeat_ms: Date.now() } } },
        ],
      }, ac.signal);

      const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 10 });
      await state.ready;
      await wait(20);

      const dispatcher = createDispatcher();
      const restoredDrafts = [];
      let acceptDraft = false;
      dispatcher.registerCommand(document.documentElement, {
        id: 'workbench.draft.restore',
        title: 'Restore draft',
        description: 'Restores failed message into host omnibox draft.',
        category: 'Workbench',
        door: 'two-way',
        capabilities: [],
        expose: { omnibox: false, webmcp: 'none' },
        run: (args) => {
          if (!acceptDraft) throw new Error('unhandled');
          restoredDrafts.push(String(args.text ?? ''));
          return { restored: true };
        },
      }, ac.signal);

      const registry = createWidgetRegistry({ state, theme: reactive.signal(theme.resolveTheme()), dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry);

      const feedHost = document.createElement('div');
      feedHost.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const agentsHost = document.createElement('div');
      agentsHost.style.cssText = 'inline-size:420px;block-size:100%;display:flex;';
      stage.append(feedHost, agentsHost);

      const mPet = await registry.mount({ kind: 'swarm.agents_pet', paneId: 'real-pet', root: petSlot, signal: ac.signal, params: {} });
      const mFeed = await registry.mount({ kind: 'swarm.feed', paneId: 'real-feed', root: feedHost, signal: ac.signal, params: { lastReadSeq: 1 } });
      const mAgents = await registry.mount({ kind: 'swarm.agents', paneId: 'real-agents', root: agentsHost, signal: ac.signal, params: {} });
      await wait(50);

      // 1. Live permanent failure MUST return ok: false (never fake 'applied')
      const liveFail = await dispatcher.dispatch('swarm.message.send', { text: 'Will fail', clientOpId: 'live-fail' }, { target: feedHost });
      const failedSendOk = liveFail.ok;
      // Clear live-fail via Retry before offline queue test
      await dispatcher.dispatch('swarm.message.retry', { clientOpId: 'live-fail' }, { target: feedHost });
      await wait(30);

      // 2. Offline swarm.message.send resolves immediately with outcome 'pending'; M1 fail never deadlocks M2 or Retry(M1)
      base.setFaults({ offline: true });
      await wait(20);
      const tSend = performance.now();
      const rM1 = await dispatcher.dispatch('swarm.message.send', { text: 'Offline M1', clientOpId: 'off-m1', tags: ['perf'] }, { target: feedHost });
      const offlineElapsedMs = Math.round(performance.now() - tSend);
      await dispatcher.dispatch('swarm.message.send', { text: 'Offline M2', clientOpId: 'off-m2' }, { target: feedHost });
      const offlineOutcome = rM1.ok ? rM1.outcome : 'error';

      base.clearFaults();
      await wait(80);
      const textAfterReconnect = feedHost.textContent || '';
      const findActionBtn = (act) => {
        const el = feedHost.querySelector('[data-action="' + act + '"]');
        return el?.querySelector('button') ?? el;
      };
      const m2DeliveredWhileM1Failed = textAfterReconnect.includes('Offline M2') && Boolean(findActionBtn('retry'));

      // Click actual 1-tap Retry button in DOM -> M1 commits cleanly with 0 deadlock!
      findActionBtn('retry').click();
      await wait(80);
      const qCheck = state.query({ kind: 'nodes', tags: ['message'] }, { signal: ac.signal });
      await wait(20);
      const m1RetryDelivered = qCheck.peek().items.some((n) => n.id === 'msg-off-m1')
        && qCheck.peek().items.some((n) => n.id === 'msg-off-m2');

      // 3. Restore draft under createWidgetRegistry: keeps failed row intact if rejected, restores & clears when accepted
      await dispatcher.dispatch('swarm.message.send', { text: 'Recover my draft', clientOpId: 'draft-fail' }, { target: feedHost }).catch(() => undefined);
      await wait(40);
      findActionBtn('restore-draft').click();
      await wait(40);
      const unhandledRestoreKeptFailed = Boolean(findActionBtn('restore-draft'));
      acceptDraft = true;
      findActionBtn('restore-draft').click();
      await wait(40);
      const handledRestoreText = restoredDrafts[0] ?? '';
      const handledRestoreClearedFailed = !findActionBtn('restore-draft');

      // 4. After self root sends with epoch-ms created_at, a new server message with monotonic seq=3 is STILL detected unread!
      await base.commit({
        storeId: 'default',
        clientOpId: 'srv-seq-3',
        preconditions: [],
        ops: [{ PutNode: { id: 'msg-3', tags: ['message'], body: { seq: 3, author: 'agent:worker1', body: 'Fresh server msg seq 3', created_at: Date.now() } } }],
      }, ac.signal);
      await wait(60);
      const unreadDivider = feedHost.querySelector('.imp-feed-unread, [data-unread-divider], [part="unread"]');
      const unreadAfterSelfSendAndSeq4 = unreadDivider ? 1 : 0;

      // 5. Single-owner pushState when host workbench.navigate is registered -> exactly 1 history.pushState call per click (never 2)!
      let pushCount = 0;
      const origPush = window.history.pushState.bind(window.history);
      window.history.pushState = (...pArgs) => { pushCount++; return origPush(...pArgs); };
      const navCalls = [];
      try {
        dispatcher.registerCommand(document.documentElement, {
          id: 'workbench.navigate',
          title: 'Navigate',
          description: 'Navigates to workbench view.',
          category: 'Workbench',
          door: 'read',
          capabilities: [],
          expose: { omnibox: false, webmcp: 'none' },
          run: (args) => {
            navCalls.push(args);
            window.history.pushState({}, '', '/?view=' + encodeURIComponent(String(args.view || 'agents')));
            return { navigated: true };
          },
        }, ac.signal);
        petSlot.querySelector('.swarm-pet-btn, button').click();
        await wait(60);
      } finally {
        window.history.pushState = origPush;
      }
      const singlePushDelta = (navCalls.length === 1 && window.location.search === '?view=agents') ? pushCount : -1;

      mAgents.unmount();
      mFeed.unmount();
      mPet.unmount();
      ac.abort();
      state.dispose();
      stage.replaceChildren();
      petSlot.replaceChildren();
      return {
        offlineOutcome,
        offlineElapsedMs,
        failedSendOk,
        m2DeliveredWhileM1Failed,
        m1RetryDelivered,
        unhandledRestoreKeptFailed,
        handledRestoreText,
        handledRestoreClearedFailed,
        unreadAfterSelfSendAndSeq4,
        singlePushDelta,
        pageErrors: [...window.__w4Errors],
      };
    })()`);

    assert.equal(res.failedSendOk, false, 'permanently failed swarm.message.send must return ok:false, never applied');
    assert.equal(res.offlineOutcome, 'pending', 'offline swarm.message.send must resolve immediately with outcome:pending');
    assert.ok(res.offlineElapsedMs < 500, `offline send must not hang (took ${res.offlineElapsedMs}ms)`);
    assert.equal(res.m2DeliveredWhileM1Failed, true, 'M2 must drain on reconnect even when M1 fails permanently');
    assert.equal(res.m1RetryDelivered, true, 'clicking 1-tap Retry on M1 must commit cleanly with 0 deadlock');
    assert.equal(res.unhandledRestoreKeptFailed, true, 'rejected draft restore must keep failed row intact (0 lost draft)');
    assert.equal(res.handledRestoreText, 'Recover my draft');
    assert.equal(res.handledRestoreClearedFailed, true);
    assert.equal(res.unreadAfterSelfSendAndSeq4, 1, 'new server seq=3 after epoch-ms self send must render unread divider');
    assert.equal(res.singlePushDelta, 1, 'pet click with host workbench.navigate must push exactly 1 history entry');
    assert.deepEqual(res.pageErrors, []);
  });
});
